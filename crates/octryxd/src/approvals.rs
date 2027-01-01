//! Fila de aprovação humana para comandos `ask` da política (L3, D26).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use octryx_core::api::{
    ApprovalDecideParams, ApprovalListResult, ApprovalOutcome, ApprovalRequest, HookAction,
    HookDecision,
};
use octryx_core::{
    EventBuilder, EventId, Message, MessageKind, MessageRefs, Participant, RunId, SessionId,
    SessionRole, Subject, SubjectFilter, TaskId,
};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;
use tracing::warn;
use uuid::Uuid;

use crate::guardrails::dispatch_notification;
use crate::sessions::{ReviewerWaitGuard, SessionEntry, SessionError, SessionService};

/// Validade de uma liberação de uso único criada por aprovação após o prazo.
pub(crate) const APPROVAL_GRANT_TTL: ChronoDuration = ChronoDuration::minutes(30);

/// Tempo máximo em que um pedido aberto segura os relógios da task/rodada.
pub(crate) const APPROVAL_WAIT_MAX_DURATION: ChronoDuration = ChronoDuration::hours(24);

/// Nome da "ferramenta" do pedido que abre a parada por negações (ver `denials.rs`).
pub(crate) const DENIAL_STOP_TOOL: &str = "octryx:denial_limit";

/// Nome da "ferramenta" do pedido de entrega que altera configuração de agente (ver `cycle.rs`).
pub(crate) const PROTECTED_DELIVERY_TOOL: &str = "octryx:protected_paths";

/// Quantos arquivos o pedido de entrega lista.
pub(crate) const PROTECTED_DELIVERY_MAX_FILES: usize = 10;

/// Resposta do humano ao pedido de entrega com caminho protegido.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeliveryDecision {
    Approved,
    Denied(Option<String>),
    /// Pedido cancelado sem decisão (pausa, fim da run, encerramento): a task segue `SUBMITTED`.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct ApprovalKey {
    pub(crate) session_id: SessionId,
    pub(crate) tool: String,
    pub(crate) command_hash: [u8; 32],
    pub(crate) workdir: String,
}

impl ApprovalKey {
    pub(crate) fn new(
        session_id: SessionId,
        tool: String,
        fingerprint: &str,
        workdir: String,
    ) -> Self {
        let digest = Sha256::digest(fingerprint.as_bytes());
        let mut command_hash = [0u8; 32];
        command_hash.copy_from_slice(&digest);
        Self {
            session_id,
            tool,
            command_hash,
            workdir,
        }
    }
}

pub(crate) struct ApprovalGrant {
    pub(crate) approval_id: String,
    pub(crate) key: ApprovalKey,
    pub(crate) run_id: Option<RunId>,
    pub(crate) note: Option<String>,
    pub(crate) expires_at: DateTime<Utc>,
}

struct PendingApproval {
    seq: u64,
    key: ApprovalKey,
    request: ApprovalRequest,
    run_id: Option<RunId>,
    tx: Option<oneshot::Sender<ApprovalOutcome>>,
    _wait_guard: Option<ReviewerWaitGuard>,
    hook_allow_carries_reason: bool,
    /// Pedido de parada por negações: nunca vira liberação de uso único.
    denial_stop: bool,
}

struct TakenApproval {
    key: ApprovalKey,
    request: ApprovalRequest,
    run_id: Option<RunId>,
    tx: Option<oneshot::Sender<ApprovalOutcome>>,
    _wait_guard: Option<ReviewerWaitGuard>,
    hook_allow_carries_reason: bool,
    denial_stop: bool,
}

enum BeginApproval {
    Granted(ApprovalGrant),
    Duplicate(String),
    Enqueued(oneshot::Receiver<ApprovalOutcome>),
}

enum DecisionTakeError {
    Changed,
    NotFound,
    Truncated,
}

#[derive(Default)]
struct ApprovalState {
    next_seq: u64,
    pending: BTreeMap<String, PendingApproval>,
    grants: Vec<ApprovalGrant>,
}

/// Fila concorrente de pedidos de aprovação humana pendentes no daemon.
#[derive(Default)]
pub(crate) struct ApprovalQueue {
    state: Mutex<ApprovalState>,
}

impl ApprovalQueue {
    fn begin_or_enqueue<F>(
        &self,
        key: ApprovalKey,
        request: ApprovalRequest,
        run_id: Option<RunId>,
        now: DateTime<Utc>,
        hook_allow_carries_reason: bool,
        make_guard: F,
    ) -> BeginApproval
    where
        F: FnOnce() -> Option<ReviewerWaitGuard>,
    {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        state.grants.retain(|g| g.expires_at > now);
        if let Some(pos) = state.grants.iter().position(|g| g.key == key) {
            return BeginApproval::Granted(state.grants.swap_remove(pos));
        }
        if let Some(existing) = state.pending.values().find(|p| p.key == key) {
            return BeginApproval::Duplicate(existing.request.approval_id.clone());
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let (tx, rx) = oneshot::channel();
        let id = request.approval_id.clone();
        let wait_guard = make_guard();
        state.pending.insert(
            id,
            PendingApproval {
                seq,
                key,
                request,
                run_id,
                tx: Some(tx),
                _wait_guard: wait_guard,
                hook_allow_carries_reason,
                denial_stop: false,
            },
        );
        BeginApproval::Enqueued(rx)
    }

    /// Abre o pedido de parada por negações (sem hook esperando). `false` se já há um da sessão.
    fn enqueue_denial_stop(
        &self,
        request: ApprovalRequest,
        run_id: Option<RunId>,
        wait_guard: Option<ReviewerWaitGuard>,
    ) -> bool {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        if state
            .pending
            .values()
            .any(|p| p.denial_stop && p.request.session_id == request.session_id)
        {
            return false;
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let key = ApprovalKey::new(
            request.session_id.clone(),
            request.tool.clone(),
            &request.approval_id,
            request.workdir.clone(),
        );
        state.pending.insert(
            request.approval_id.clone(),
            PendingApproval {
                seq,
                key,
                request,
                run_id,
                tx: None,
                _wait_guard: wait_guard,
                hook_allow_carries_reason: false,
                denial_stop: true,
            },
        );
        true
    }

    fn mark_expired(&self, approval_id: &str) -> Option<(ApprovalRequest, Option<RunId>)> {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        let entry = state.pending.get_mut(approval_id)?;
        entry.tx.take()?;
        entry.request.waiting_decision = true;
        Some((entry.request.clone(), entry.run_id.clone()))
    }

    fn take_for_decision(
        &self,
        approval_id: &str,
        approve: bool,
        expected_late: Option<bool>,
        now: DateTime<Utc>,
    ) -> Result<TakenApproval, DecisionTakeError> {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        let Some(entry) = state.pending.get(approval_id) else {
            return Err(DecisionTakeError::NotFound);
        };
        let late = entry.request.waiting_decision
            || entry.request.expires_at <= now
            || entry.tx.as_ref().is_none_or(oneshot::Sender::is_closed);
        if expected_late.is_some_and(|expected| expected != late) {
            return Err(DecisionTakeError::Changed);
        }
        if approve && entry.request.command_truncated {
            return Err(DecisionTakeError::Truncated);
        }
        let p = state.pending.remove(approval_id).expect("checked above");
        Ok(TakenApproval {
            key: p.key,
            request: p.request,
            run_id: p.run_id,
            tx: p.tx,
            _wait_guard: p._wait_guard,
            hook_allow_carries_reason: p.hook_allow_carries_reason,
            denial_stop: p.denial_stop,
        })
    }

    fn insert_grant(&self, grant: ApprovalGrant, now: DateTime<Utc>) {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        state.grants.retain(|g| g.expires_at > now);
        state.grants.push(grant);
    }

    fn take_matching_and_drop_grants<F, G>(
        &self,
        mut pred: F,
        mut grant_pred: G,
    ) -> Vec<TakenApproval>
    where
        F: FnMut(&PendingApproval) -> bool,
        G: FnMut(&ApprovalGrant) -> bool,
    {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        state.grants.retain(|g| !grant_pred(g));
        let keys: Vec<String> = state
            .pending
            .iter()
            .filter(|(_, v)| pred(v))
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(p) = state.pending.remove(&key) {
                out.push(TakenApproval {
                    key: p.key,
                    request: p.request,
                    run_id: p.run_id,
                    tx: p.tx,
                    _wait_guard: p._wait_guard,
                    hook_allow_carries_reason: p.hook_allow_carries_reason,
                    denial_stop: p.denial_stop,
                });
            }
        }
        out
    }

    /// Há pedido aberto da sessão, esperando o humano.
    pub(crate) fn has_pending_requests(&self) -> bool {
        !self
            .state
            .lock()
            .expect("approval queue")
            .pending
            .is_empty()
    }
    pub(crate) fn has_open(&self, session_id: &SessionId) -> bool {
        let state = self.state.lock().expect("approval queue mutex poisoned");
        state
            .pending
            .values()
            .any(|p| p.request.session_id == *session_id)
    }

    fn list_ordered(&self) -> Vec<ApprovalRequest> {
        let state = self.state.lock().expect("approval queue mutex poisoned");
        let mut items: Vec<(DateTime<Utc>, u64, ApprovalRequest)> = state
            .pending
            .values()
            .map(|p| {
                let mut request = p.request.clone();
                request.waiting_decision |= p.tx.as_ref().is_none_or(oneshot::Sender::is_closed);
                (request.requested_at, p.seq, request)
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        items.into_iter().map(|(_, _, req)| req).collect()
    }
}

/// Entrega que altera caminho protegido, para `request_delivery_approval`.
pub(crate) struct ProtectedDelivery<'a> {
    pub(crate) task_id: &'a TaskId,
    pub(crate) session_id: &'a SessionId,
    pub(crate) run_id: Option<&'a RunId>,
    pub(crate) workdir: &'a std::path::Path,
    pub(crate) commit: &'a str,
    pub(crate) files: &'a [String],
    pub(crate) notify: &'a octryx_core::config::NotifyConfig,
}

pub(crate) struct HookAskContext {
    pub(crate) task_id: Option<TaskId>,
    pub(crate) tool: String,
    pub(crate) summary: String,
    /// Identifica a ação exata (ver `approval_fingerprint`).
    pub(crate) fingerprint: String,
    pub(crate) command: String,
    pub(crate) command_truncated: bool,
    pub(crate) workdir: String,
    pub(crate) rule: Option<String>,
    pub(crate) targets: Vec<String>,
}

impl SessionService {
    /// Substitui o timeout de aprovação em testes (mantendo o valor do `octryx.toml` em produção).
    #[doc(hidden)]
    pub fn set_approval_timeout_override(&self, timeout: Duration) {
        *self
            .inner
            .approval_timeout_override
            .write()
            .expect("approval_timeout_override rwlock poisoned") = Some(timeout);
    }

    /// `approval.list`: lista pedidos abertos (esperando hook ou após timeout) do mais antigo ao mais novo.
    pub async fn approval_list(&self) -> Result<ApprovalListResult, SessionError> {
        Ok(ApprovalListResult {
            pending: self.inner.approvals.list_ordered(),
        })
    }

    /// `approval.decide`: aprova ou nega um pedido aberto.
    ///
    /// Pedidos com comando cortado acima de 16 KiB só podem ser negados.
    /// Quando o pedido já venceu o prazo do hook, envia mensagem do runtime ao agente e,
    /// se aprovado, cria uma liberação de uso único válida por 30 minutos.
    pub async fn approval_decide(
        &self,
        params: ApprovalDecideParams,
    ) -> Result<ApprovalOutcome, SessionError> {
        let taken = match self.inner.approvals.take_for_decision(
            &params.approval_id,
            params.approve,
            params.expected_late,
            self.inner.clock.now(),
        ) {
            Ok(taken) => taken,
            Err(DecisionTakeError::Changed) => {
                return Err(SessionError::InvalidParams(
                    "prazo do pedido mudou, revise novamente".into(),
                ));
            }
            Err(DecisionTakeError::NotFound) => {
                return Err(SessionError::ApprovalNotFound(params.approval_id));
            }
            Err(DecisionTakeError::Truncated) => {
                return Err(SessionError::InvalidParams(
                    "pedido com comando cortado acima de 16 KiB não pode ser aprovado; negue o pedido"
                        .to_string(),
                ));
            }
        };

        let now = self.inner.clock.now();
        if params.approve
            && let Some(run) = &taken.run_id
            && crate::workspace::managed(&self.inner.data_dir, run)?
            && (taken.request.expires_at <= now
                || self.is_run_pausing_or_paused(Some(run))
                || !self
                    .inner
                    .entries
                    .read()
                    .expect("sessions")
                    .get(&taken.key.session_id)
                    .is_some_and(|e| {
                        !e.is_exited()
                            && e.run_id.as_ref() == Some(run)
                            && e.live_workspace().is_ok()
                    }))
        {
            return Err(SessionError::Forbidden(
                "aprovação expirada ou sessão revogada".into(),
            ));
        }
        let note = params.note.filter(|s| !s.trim().is_empty());
        let outcome = ApprovalOutcome {
            approval_id: taken.request.approval_id.clone(),
            approved: params.approve,
            note: note.clone(),
            decided_by: "human".to_string(),
        };
        // Hook que morreu antes da resposta também não recebe a decisão: vale como tardia.
        let late_decision = taken.tx.as_ref().is_none_or(oneshot::Sender::is_closed);

        if params.approve && late_decision && params.expected_late == Some(false) {
            return Err(SessionError::InvalidParams(
                "hook encerrado durante a confirmação".into(),
            ));
        }
        if params.approve
            && late_decision
            && !taken.denial_stop
            && taken.request.tool != "octryx:github"
            && taken.request.tool != "octryx:deploy"
        {
            self.inner.approvals.insert_grant(
                ApprovalGrant {
                    approval_id: taken.request.approval_id.clone(),
                    key: taken.key.clone(),
                    run_id: taken.run_id.clone(),
                    note: note.clone(),
                    expires_at: now + APPROVAL_GRANT_TTL,
                },
                now,
            );
        }

        self.publish_approval_event(
            &taken.request.approval_id,
            "decided",
            taken.request.task_id.as_ref(),
            taken.run_id.as_ref(),
            &outcome,
        )
        .await?;

        if taken.denial_stop {
            self.finish_denial_stop(
                &taken.request,
                taken.run_id.as_ref(),
                params.approve,
                note.as_deref(),
                now,
            )
            .await;
            drop(taken._wait_guard);
            self.notify_session_activity(&taken.request.session_id);
            return Ok(outcome);
        }
        if !params.approve && late_decision {
            self.count_late_denial(&taken.request).await;
        }

        let should_send_runtime_msg =
            late_decision || (params.approve && note.is_some() && !taken.hook_allow_carries_reason);
        if should_send_runtime_msg {
            let body = format_runtime_decision_message(
                &taken.request,
                params.approve,
                note.as_deref(),
                params.approve && late_decision,
            );
            self.send_approval_runtime_message(
                &taken.request.session_id,
                taken.request.task_id.as_ref(),
                taken.run_id.as_ref(),
                body,
                now,
            )
            .await;
        }

        if let Some(tx) = taken.tx {
            let _ = tx.send(outcome.clone());
        }
        // Solta explicitamente a trava de relógio e acorda o watchdog para recalcular os prazos.
        drop(taken._wait_guard);
        self.notify_session_activity(&taken.request.session_id);

        Ok(outcome)
    }

    pub(crate) async fn request_hook_approval(
        &self,
        entry: &SessionEntry,
        ctx: HookAskContext,
        human_denied: &mut bool,
    ) -> Result<HookDecision, SessionError> {
        let timeout = self
            .inner
            .approval_timeout_override
            .read()
            .expect("approval_timeout_override rwlock poisoned")
            .unwrap_or(entry.approval_timeout);

        let approval_id = format!("apr-{}", Uuid::new_v4().simple());
        let requested_at = self.inner.clock.now();
        let timeout_chrono =
            ChronoDuration::from_std(timeout).unwrap_or_else(|_| ChronoDuration::seconds(300));
        let expires_at = requested_at + timeout_chrono;

        let key = ApprovalKey::new(
            entry.id.clone(),
            ctx.tool.clone(),
            &ctx.fingerprint,
            ctx.workdir.clone(),
        );
        let req = ApprovalRequest {
            approval_id: approval_id.clone(),
            session_id: entry.id.clone(),
            role: entry.role,
            task_id: ctx.task_id.clone(),
            tool: ctx.tool.clone(),
            summary: ctx.summary.clone(),
            command: ctx.command,
            command_truncated: ctx.command_truncated,
            workdir: ctx.workdir,
            rule: ctx.rule.clone(),
            targets: ctx.targets,
            requested_at,
            expires_at,
            waiting_decision: false,
        };

        let mut rx = match self.inner.approvals.begin_or_enqueue(
            key,
            req.clone(),
            entry.run_id.clone(),
            requested_at,
            entry.adapter.hook_allow_carries_reason(),
            || {
                if entry.role == SessionRole::Worker {
                    ctx.task_id.as_ref().map(|tid| self.approval_wait(tid))
                } else {
                    None
                }
            },
        ) {
            BeginApproval::Granted(grant) => {
                let consumed_payload = serde_json::json!({
                    "approval_id": grant.approval_id,
                    "session_id": entry.id,
                    "tool": ctx.tool,
                    "workdir": req.workdir,
                });
                let _ = self
                    .publish_approval_event(
                        &grant.approval_id,
                        "consumed",
                        ctx.task_id.as_ref(),
                        entry.run_id.as_ref(),
                        &consumed_payload,
                    )
                    .await;
                let reason = match grant.note.filter(|s| !s.trim().is_empty()) {
                    Some(note) => {
                        format!(
                            "aprovado pelo humano (pedido {}): {note}",
                            grant.approval_id
                        )
                    }
                    None => format!("aprovado pelo humano (pedido {})", grant.approval_id),
                };
                return Ok(HookDecision {
                    action: HookAction::Allow,
                    reason,
                    rule: ctx.rule,
                });
            }
            BeginApproval::Duplicate(existing_id) => {
                return Ok(HookDecision {
                    action: HookAction::Deny,
                    reason: waiting_decision_reason(&existing_id),
                    rule: ctx.rule,
                });
            }
            BeginApproval::Enqueued(rx) => rx,
        };

        entry.activity_notify.notify_waiters();

        self.publish_approval_event(
            &approval_id,
            "requested",
            ctx.task_id.as_ref(),
            entry.run_id.as_ref(),
            &req,
        )
        .await?;

        dispatch_notification(
            &entry.notify,
            "approval.requested",
            format!("Octryx: aprovação pedida ({})", entry.id),
            format!("Pedido {approval_id}. Confira octryx approvals ou Ctrl-] a."),
        );
        if entry.role == SessionRole::Worker
            && let Some(lead) = &entry.lead_session_id
        {
            let message = format!(
                "Worker {} aguarda aprovação humana ({approval_id}). Avise o humano para consultar octryx approvals. Aguarde a decisão sem repetir a ação.",
                entry.id
            );
            self.publish_runtime_message(lead, ctx.task_id.as_ref(), message)
                .await;
        }

        let outcome_res = tokio::select! {
            res = &mut rx => Some(res),
            () = tokio::time::sleep(timeout) => None,
        };

        let outcome = match outcome_res {
            Some(Ok(outcome)) => outcome,
            Some(Err(_)) => {
                return Ok(HookDecision {
                    action: HookAction::Deny,
                    reason: "pedido de aprovação cancelado".to_string(),
                    rule: ctx.rule,
                });
            }
            None => {
                if let Some((expired_req, run_id)) = self.inner.approvals.mark_expired(&approval_id)
                {
                    let expired = ApprovalOutcome {
                        approval_id: expired_req.approval_id.clone(),
                        approved: false,
                        note: Some(
                            "tempo limite de aprovação esgotado; pedido continua aberto"
                                .to_string(),
                        ),
                        decided_by: "timeout".to_string(),
                    };
                    self.publish_approval_event(
                        &expired_req.approval_id,
                        "expired",
                        expired_req.task_id.as_ref(),
                        run_id.as_ref(),
                        &expired,
                    )
                    .await?;
                    return Ok(HookDecision {
                        action: HookAction::Deny,
                        reason: waiting_decision_reason(&approval_id),
                        rule: ctx.rule,
                    });
                } else {
                    match rx.await {
                        Ok(outcome) => outcome,
                        Err(_) => {
                            return Ok(HookDecision {
                                action: HookAction::Deny,
                                reason: "pedido de aprovação cancelado".to_string(),
                                rule: ctx.rule,
                            });
                        }
                    }
                }
            }
        };

        *human_denied = !outcome.approved && outcome.decided_by == "human";
        Ok(outcome_to_hook_decision(outcome, ctx.rule))
    }

    pub(crate) async fn cancel_domain(&self, id: &str) {
        self.cancel_external(id, "conexão de proxy encerrada").await;
    }

    pub(crate) async fn cancel_github(&self, id: &str) {
        self.cancel_external(id, "autorização GitHub encerrada")
            .await;
    }

    async fn cancel_external(&self, id: &str, reason: &str) {
        let taken = self
            .inner
            .approvals
            .take_matching_and_drop_grants(|p| p.request.approval_id == id, |_| false);
        self.cancel_taken_approvals(taken, reason, "core").await;
    }

    pub(crate) async fn request_domain(
        &self,
        owner: &crate::network::Owner,
        target: &str,
        notify: &octryx_core::config::NotifyConfig,
    ) -> Result<Option<(String, oneshot::Receiver<ApprovalOutcome>)>, SessionError> {
        let requested_at = self.inner.clock.now();
        let approval_id = format!("apr-{}", Uuid::new_v4().simple());
        let req = ApprovalRequest {
            approval_id: approval_id.clone(),
            session_id: owner.session.clone(),
            role: owner.role,
            task_id: owner.task.clone(),
            tool: "octryx:network".into(),
            summary: format!(
                "Liberar {target} para novas conexões desta run? A tentativa atual foi bloqueada."
            ),
            command: target.into(),
            command_truncated: false,
            workdir: owner.workdir.display().to_string(),
            rule: Some("network_domains".into()),
            targets: vec![target.into()],
            requested_at,
            expires_at: requested_at + APPROVAL_WAIT_MAX_DURATION,
            waiting_decision: true,
        };
        self.request_external(req, owner.run.as_ref(), notify).await
    }

    pub(crate) async fn request_github(
        &self,
        entry: &crate::sessions::SessionEntry,
        repo: &str,
        action: &str,
        command: String,
    ) -> Result<Option<(String, oneshot::Receiver<ApprovalOutcome>)>, SessionError> {
        let requested_at = self.inner.clock.now();
        let req = ApprovalRequest {
            approval_id: format!("apr-{}", Uuid::new_v4().simple()),
            session_id: entry.id.clone(),
            role: entry.role,
            task_id: None,
            tool: "octryx:github".into(),
            summary: format!(
                "GitHub {action} em {repo}. Confira os dados completos em octryx approvals."
            ),
            command,
            command_truncated: false,
            workdir: entry.spec.workdir.display().to_string(),
            rule: Some("github".into()),
            targets: vec![repo.into()],
            requested_at,
            expires_at: requested_at + ChronoDuration::minutes(10),
            waiting_decision: true,
        };
        self.request_external(req, entry.run_id.as_ref(), &entry.notify)
            .await
    }

    pub(crate) async fn request_deploy(
        &self,
        entry: &crate::sessions::SessionEntry,
        action: &str,
        sha: String,
    ) -> Result<Option<(String, oneshot::Receiver<ApprovalOutcome>)>, SessionError> {
        let requested_at = self.inner.clock.now();
        let req = ApprovalRequest {
            approval_id: format!("apr-{}", Uuid::new_v4().simple()),
            session_id: entry.id.clone(),
            role: entry.role,
            task_id: None,
            tool: "octryx:deploy".into(),
            summary: format!("Autorizar {action} no commit {sha}?"),
            command: format!("{action} {sha}"),
            command_truncated: false,
            workdir: entry.spec.workdir.display().to_string(),
            rule: Some("deploy".into()),
            targets: vec![sha],
            requested_at,
            expires_at: requested_at + ChronoDuration::minutes(10),
            waiting_decision: true,
        };
        self.request_external(req, entry.run_id.as_ref(), &entry.notify)
            .await
    }

    pub(crate) async fn cancel_deploy(&self, id: &str) {
        self.cancel_external(id, "autorização de deploy encerrada")
            .await;
    }
    async fn request_external(
        &self,
        req: ApprovalRequest,
        run: Option<&RunId>,
        notify: &octryx_core::config::NotifyConfig,
    ) -> Result<Option<(String, oneshot::Receiver<ApprovalOutcome>)>, SessionError> {
        let approval_id = req.approval_id.clone();
        let requested_at = req.requested_at;
        // A capacidade só pode nascer da resposta ao pedido original do solicitante.
        let key = ApprovalKey::new(
            req.session_id.clone(),
            req.tool.clone(),
            &approval_id,
            req.workdir.clone(),
        );
        let BeginApproval::Enqueued(rx) = self.inner.approvals.begin_or_enqueue(
            key,
            req.clone(),
            run.cloned(),
            requested_at,
            true,
            || req.task_id.as_ref().map(|id| self.approval_wait(id)),
        ) else {
            return Ok(None);
        };
        if let Err(err) = self
            .publish_approval_event(&approval_id, "requested", req.task_id.as_ref(), run, &req)
            .await
        {
            drop(self.inner.approvals.take_matching_and_drop_grants(
                |p| p.request.approval_id == approval_id,
                |_| false,
            ));
            return Err(err);
        }
        dispatch_notification(
            notify,
            "approval.requested",
            format!("Octryx: aprovação pedida ({})", req.session_id),
            req.summary,
        );
        Ok(Some((approval_id, rx)))
    }

    /// Abre o pedido de aprovação de uma entrega que altera caminho protegido e espera o humano.
    /// O relógio da task fica parado enquanto o pedido está aberto. A chave inclui o commit:
    /// aprovar vale só para ele. Quem decide é o humano (`approval.decide` é `HumanAction`).
    pub(crate) async fn request_delivery_approval(
        &self,
        delivery: &ProtectedDelivery<'_>,
    ) -> Result<DeliveryDecision, SessionError> {
        let visible = |raw: &str| crate::policy::sanitize_command_for_approval(raw, None, 4096).0;
        let shown: Vec<String> = delivery
            .files
            .iter()
            .take(PROTECTED_DELIVERY_MAX_FILES)
            .map(|f| visible(f))
            .collect();
        let mut command = format!("task: {}\ncommit: {}\n", delivery.task_id, delivery.commit);
        for file in &shown {
            command.push_str(file);
            command.push('\n');
        }
        if delivery.files.len() > shown.len() {
            command.push_str(&format!(
                "... e mais {} arquivo(s)\n",
                delivery.files.len() - shown.len()
            ));
        }
        let approval_id = format!("apr-{}", Uuid::new_v4().simple());
        let requested_at = self.inner.clock.now();
        let req = ApprovalRequest {
            approval_id: approval_id.clone(),
            session_id: delivery.session_id.clone(),
            role: SessionRole::Worker,
            task_id: Some(delivery.task_id.clone()),
            tool: PROTECTED_DELIVERY_TOOL.to_string(),
            summary: format!(
                "entrega da task {} exige revisão de caminhos protegidos ({} arquivo(s))",
                delivery.task_id,
                delivery.files.len()
            ),
            command,
            command_truncated: false,
            workdir: delivery.workdir.display().to_string(),
            rule: Some("protected_paths".to_string()),
            targets: shown,
            requested_at,
            expires_at: requested_at + APPROVAL_WAIT_MAX_DURATION,
            waiting_decision: true,
        };
        let key = ApprovalKey::new(
            delivery.session_id.clone(),
            req.tool.clone(),
            delivery.commit,
            req.workdir.clone(),
        );
        let rx = match self.inner.approvals.begin_or_enqueue(
            key,
            req.clone(),
            delivery.run_id.cloned(),
            requested_at,
            // O ciclo avisa o worker por conta própria; sem mensagem extra do runtime.
            true,
            || Some(self.approval_wait(delivery.task_id)),
        ) {
            BeginApproval::Granted(_) => return Ok(DeliveryDecision::Approved),
            BeginApproval::Duplicate(existing) => {
                warn!(approval_id = %existing, task = %delivery.task_id, "entrega já tem pedido aberto");
                return Ok(DeliveryDecision::Cancelled);
            }
            BeginApproval::Enqueued(rx) => rx,
        };
        if let Err(err) = self
            .publish_approval_event(
                &approval_id,
                "requested",
                Some(delivery.task_id),
                delivery.run_id,
                &req,
            )
            .await
        {
            // Sem o evento o pedido não sobreviveria à reconciliação: tira da fila.
            drop(self.inner.approvals.take_matching_and_drop_grants(
                |p| p.request.approval_id == approval_id,
                |_| false,
            ));
            return Err(err);
        }
        dispatch_notification(
            delivery.notify,
            "approval.requested",
            format!("Octryx: aprovação pedida ({})", delivery.session_id),
            req.summary.clone(),
        );
        Ok(match rx.await {
            Ok(outcome) if outcome.approved => DeliveryDecision::Approved,
            Ok(outcome) if outcome.decided_by == "human" => DeliveryDecision::Denied(outcome.note),
            _ => DeliveryDecision::Cancelled,
        })
    }

    /// Abre o pedido de parada por negações. Pedido de worker segura o relógio da task.
    pub(crate) async fn enqueue_denial_stop(
        &self,
        role: SessionRole,
        run_id: Option<&RunId>,
        req: ApprovalRequest,
        task_id: Option<&TaskId>,
    ) -> bool {
        let guard = if role == SessionRole::Worker {
            task_id.map(|tid| self.approval_wait(tid))
        } else {
            None
        };
        if !self
            .inner
            .approvals
            .enqueue_denial_stop(req.clone(), run_id.cloned(), guard)
        {
            return false;
        }
        if let Err(err) = self
            .publish_approval_event(&req.approval_id, "requested", task_id, run_id, &req)
            .await
        {
            warn!(approval_id = %req.approval_id, error = %err, "falha ao publicar pedido de parada por negações");
            // Sem o evento o pedido não sobreviveria à reconciliação: tira da fila.
            let taken = self.inner.approvals.take_matching_and_drop_grants(
                |p| p.request.approval_id == req.approval_id,
                |_| false,
            );
            drop(taken);
            return false;
        }
        true
    }

    /// Decisão do humano sobre a parada: aprovar libera e zera; negar mantém parado.
    /// Nos dois casos o agente recebe a nota do humano.
    async fn finish_denial_stop(
        &self,
        req: &ApprovalRequest,
        run_id: Option<&RunId>,
        approved: bool,
        note: Option<&str>,
        now: DateTime<Utc>,
    ) {
        let entry = self
            .inner
            .entries
            .read()
            .expect("entries rwlock poisoned")
            .get(&req.session_id)
            .cloned();
        if let Some(entry) = entry {
            let mut st = entry.lock_denials();
            if approved {
                st.reset();
            } else {
                st.request_denied(now);
            }
        }
        let instruction = note.unwrap_or("nenhuma");
        let body = if approved {
            format!(
                "[octryx] Decisão de aprovação humana recebida.\n\
decisão: aprovado\n\
pedido: {}\n\
escopo: sessão={} liberada da parada por negações; as contagens foram zeradas\n\
instrução do humano: {instruction}\n\
próximo passo: siga o trabalho considerando a instrução do humano.",
                req.approval_id, req.session_id
            )
        } else {
            format!(
                "[octryx] Decisão de aprovação humana recebida.\n\
decisão: negado\n\
pedido: {}\n\
escopo: sessão={} continua parada por negações\n\
instrução do humano: {instruction}\n\
próximo passo: não execute comandos, escrita nem ferramentas de terceiros; não tente o mesmo efeito por outro caminho; explique o que precisava e espere.",
                req.approval_id, req.session_id
            )
        };
        self.send_approval_runtime_message(
            &req.session_id,
            req.task_id.as_ref(),
            run_id,
            body,
            now,
        )
        .await;
    }

    pub(crate) async fn deny_approvals_for_run(&self, run_id: &RunId, reason: &str) {
        let taken = self.inner.approvals.take_matching_and_drop_grants(
            |p| p.run_id.as_ref() == Some(run_id),
            |g| g.run_id.as_ref() == Some(run_id),
        );
        self.cancel_taken_approvals(taken, reason, "core").await;
    }

    pub(crate) async fn deny_approvals_for_session(&self, session_id: &SessionId, reason: &str) {
        let taken = self.inner.approvals.take_matching_and_drop_grants(
            |p| p.request.session_id == *session_id,
            |g| g.key.session_id == *session_id,
        );
        self.cancel_taken_approvals(taken, reason, "core").await;
    }

    pub(crate) async fn deny_all_approvals(&self, reason: &str) {
        let taken = self
            .inner
            .approvals
            .take_matching_and_drop_grants(|_| true, |_| true);
        self.cancel_taken_approvals(taken, reason, "core").await;
    }

    /// Marca como cancelados os pedidos que ficaram abertos antes de um reinício do daemon.
    /// Liberações de uso único ficam só em memória e nunca sobrevivem ao reinício.
    pub async fn reconcile_crashed_approvals(&self) -> Result<usize, SessionError> {
        const PAGE_SIZE: usize = 500;
        let filter = SubjectFilter::parse("approvals.>")
            .map_err(|err| octryx_bus::BusError::InvalidEvent(err.to_string()))?;
        let mut from_seq = None;
        let mut open: BTreeMap<String, (Option<TaskId>, Option<RunId>)> = BTreeMap::new();
        loop {
            let page = self.inner.bus.list(&filter, from_seq, PAGE_SIZE).await?;
            let count = page.len();
            for seq_ev in &page {
                let ev = &seq_ev.event;
                let Some(approval_id) = ev.subject.as_str().split('.').nth(1) else {
                    continue;
                };
                match ev.event_type.as_str() {
                    "requested" => {
                        open.insert(
                            approval_id.to_string(),
                            (ev.task_id.clone(), ev.run_id.clone()),
                        );
                    }
                    "decided" | "cancelled" => {
                        open.remove(approval_id);
                    }
                    _ => {}
                }
            }
            if count < PAGE_SIZE {
                break;
            }
            if let Some(last) = page.last() {
                from_seq = Some(last.seq + 1);
            } else {
                break;
            }
        }

        let mut cancelled = 0usize;
        for (approval_id, (task_id, run_id)) in open {
            let outcome = ApprovalOutcome {
                approval_id: approval_id.clone(),
                approved: false,
                note: Some("daemon reiniciado".to_string()),
                decided_by: "daemon_restart".to_string(),
            };
            self.publish_approval_event(
                &approval_id,
                "cancelled",
                task_id.as_ref(),
                run_id.as_ref(),
                &outcome,
            )
            .await?;
            cancelled += 1;
        }
        Ok(cancelled)
    }

    async fn cancel_taken_approvals(
        &self,
        taken: Vec<TakenApproval>,
        reason: &str,
        decided_by: &str,
    ) {
        for item in taken {
            let outcome = ApprovalOutcome {
                approval_id: item.request.approval_id.clone(),
                approved: false,
                note: Some(reason.to_string()),
                decided_by: decided_by.to_string(),
            };
            if let Err(err) = self
                .publish_approval_event(
                    &item.request.approval_id,
                    "cancelled",
                    item.request.task_id.as_ref(),
                    item.run_id.as_ref(),
                    &outcome,
                )
                .await
            {
                warn!(
                    approval_id = %item.request.approval_id,
                    error = %err,
                    "falha ao publicar cancelamento automático de aprovação"
                );
            }
            if let Some(tx) = item.tx {
                let _ = tx.send(outcome);
            }
            drop(item._wait_guard);
            if item.denial_stop {
                // Sessão segue parada: o próximo comando negado reabre o pedido.
                let entry = self
                    .inner
                    .entries
                    .read()
                    .expect("entries rwlock poisoned")
                    .get(&item.request.session_id)
                    .cloned();
                if let Some(entry) = entry {
                    entry.lock_denials().request_failed();
                }
            }
            self.notify_session_activity(&item.request.session_id);
        }
    }

    fn notify_session_activity(&self, session_id: &SessionId) {
        let entry = self
            .inner
            .entries
            .read()
            .expect("entries rwlock poisoned")
            .get(session_id)
            .cloned();
        if let Some(entry) = entry {
            entry.activity_notify.notify_waiters();
        }
    }

    async fn send_approval_runtime_message(
        &self,
        session_id: &SessionId,
        task_id: Option<&TaskId>,
        run_id: Option<&RunId>,
        body: String,
        now: DateTime<Utc>,
    ) {
        let dest = Participant::Agent(session_id.as_str().to_string());
        let Ok(subject) = Subject::msg(&dest) else {
            return;
        };
        let msg = Message {
            kind: MessageKind::Info,
            to: dest,
            body,
            refs: task_id.map(|id| MessageRefs {
                task_id: Some(id.clone()),
                files: Vec::new(),
            }),
            expects_reply: false,
        };
        let Ok(payload) = serde_json::to_value(&msg) else {
            return;
        };
        let mut builder = EventBuilder::new(subject, "message").payload(payload);
        if let Some(tid) = task_id {
            builder = builder.task_id(tid.clone());
        }
        if let Some(rid) = run_id {
            builder = builder.run_id(rid.clone());
        }
        let event = builder.build_with_source(Participant::Core, EventId::new(), now);
        if let Err(err) = self.inner.bus.publish(event).await {
            warn!(
                session = %session_id,
                error = %err,
                "falha ao enviar mensagem do runtime sobre decisão de aprovação"
            );
        }
    }

    pub(crate) async fn publish_approval_event<T: serde::Serialize>(
        &self,
        approval_id: &str,
        event_name: &str,
        task_id: Option<&TaskId>,
        run_id: Option<&RunId>,
        payload: &T,
    ) -> Result<(), SessionError> {
        let subject = Subject::parse(&format!("approvals.{approval_id}.{event_name}"))
            .map_err(|err| octryx_bus::BusError::InvalidEvent(err.to_string()))?;
        let val = serde_json::to_value(payload).map_err(octryx_bus::BusError::Serialization)?;
        let mut builder = EventBuilder::new(subject, event_name).payload(val);
        if let Some(tid) = task_id {
            builder = builder.task_id(tid.clone());
        }
        if let Some(rid) = run_id {
            builder = builder.run_id(rid.clone());
        }
        let event =
            builder.build_with_source(Participant::Core, EventId::new(), self.inner.clock.now());
        self.inner.bus.publish(event).await?;
        Ok(())
    }
}

fn waiting_decision_reason(approval_id: &str) -> String {
    format!(
        "pedido {approval_id} aguarda o humano; não tente o mesmo efeito por outro comando; espere a mensagem do runtime"
    )
}

fn format_runtime_decision_message(
    req: &ApprovalRequest,
    approved: bool,
    note: Option<&str>,
    grant_created: bool,
) -> String {
    let decision = if approved { "aprovado" } else { "negado" };
    let scope = if grant_created {
        format!(
            "sessão={}, ferramenta={}, pasta={}, comando={}, validade=30m (uso único)",
            req.session_id, req.tool, req.workdir, req.summary
        )
    } else {
        format!(
            "sessão={}, ferramenta={}, pasta={}, comando={}",
            req.session_id, req.tool, req.workdir, req.summary
        )
    };
    let instruction = note.unwrap_or("nenhuma");
    let next_step = if grant_created {
        "reexecute exatamente o mesmo comando, na mesma pasta e com a mesma ferramenta, para consumir a liberação de uso único."
    } else if approved {
        "siga o trabalho considerando a instrução do humano."
    } else {
        "não execute este comando nem tente o mesmo efeito por outro caminho; siga com uma alternativa segura."
    };
    format!(
        "[octryx] Decisão de aprovação humana recebida.\n\
decisão: {decision}\n\
pedido: {}\n\
escopo: {scope}\n\
instrução do humano: {instruction}\n\
próximo passo: {next_step}",
        req.approval_id
    )
}

fn outcome_to_hook_decision(outcome: ApprovalOutcome, rule: Option<String>) -> HookDecision {
    if outcome.approved {
        let reason = outcome
            .note
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "aprovado pelo humano".to_string());
        return HookDecision {
            action: HookAction::Allow,
            reason,
            rule,
        };
    }

    let reason = match outcome.decided_by.as_str() {
        "human" => outcome
            .note
            .filter(|s| !s.trim().is_empty())
            .map(|n| format!("negado pelo humano: {n}"))
            .unwrap_or_else(|| "negado pelo humano".to_string()),
        _ => outcome
            .note
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "aprovação negada".to_string()),
    };
    HookDecision {
        action: HookAction::Deny,
        reason,
        rule,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guardrails::TaskEpochHistory;
    use crate::policy::CommandPolicy;
    use octryx_bus::{Clock, ManualClock, SqliteBus};
    use octryx_core::api::ApprovalDecideParams;
    use octryx_core::config::PolicyConfig;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn sample_req(session: &SessionId, now: DateTime<Utc>, truncated: bool) -> ApprovalRequest {
        ApprovalRequest {
            approval_id: "apr-t1".to_string(),
            session_id: session.clone(),
            role: SessionRole::Worker,
            task_id: Some(TaskId::new("TASK-1").unwrap()),
            tool: "Bash".to_string(),
            summary: "rm -rf ./build".to_string(),
            command: "rm -rf ./build".to_string(),
            command_truncated: truncated,
            workdir: "/repo".to_string(),
            rule: Some("rm -rf".to_string()),
            targets: Vec::new(),
            requested_at: now,
            expires_at: now + ChronoDuration::seconds(120),
            waiting_decision: false,
        }
    }

    #[tokio::test]
    async fn workspace_expiration_cannot_create_late_grants() {
        let start = Utc::now();
        let clock = Arc::new(ManualClock::new(start));
        let dir = TempDir::new().unwrap();
        let bus = Arc::new(SqliteBus::open(dir.path().join("octryx.db")).unwrap());
        let service = SessionService::new(bus, clock.clone(), dir.path().to_owned());
        let run = RunId::new("run-expired").unwrap();
        let path = dir.path().join("runs").join(run.as_str());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("workspace.json"), "{}").unwrap();
        let sid = SessionId::new("sess-expired").unwrap();
        let req = sample_req(&sid, start, false);
        let key = ApprovalKey::new(sid, req.tool.clone(), &req.command, req.workdir.clone());
        let queue = &service.inner.approvals;
        drop(queue.begin_or_enqueue(key, req.clone(), Some(run), start, false, || None));
        clock.advance(ChronoDuration::seconds(120));
        let decision = service
            .approval_decide(ApprovalDecideParams {
                expected_late: None,
                approval_id: req.approval_id,
                approve: true,
                note: None,
            })
            .await;
        assert!(matches!(decision, Err(SessionError::Forbidden(_))));
        assert!(queue.state.lock().unwrap().grants.is_empty());
    }

    #[test]
    fn grant_expires_after_thirty_minutes_and_is_single_use() {
        let queue = ApprovalQueue::default();
        let now = Utc::now();
        let session = SessionId::new("sess-1").unwrap();
        let key = ApprovalKey::new(
            session.clone(),
            "Bash".into(),
            "rm -rf ./build",
            "/repo".into(),
        );
        queue.insert_grant(
            ApprovalGrant {
                approval_id: "apr-exp".into(),
                key: key.clone(),
                run_id: None,
                note: Some("ok".into()),
                expires_at: now + APPROVAL_GRANT_TTL,
            },
            now,
        );

        assert!(!queue.has_open(&session));
        let before_exp = now + ChronoDuration::minutes(29);
        assert!(matches!(
            queue.begin_or_enqueue(
                key.clone(),
                sample_req(&session, before_exp, false),
                None,
                before_exp,
                false,
                || None,
            ),
            BeginApproval::Granted(_)
        ));

        // Segunda tentativa já consumiu a liberação: abre pedido novo.
        assert!(matches!(
            queue.begin_or_enqueue(
                key.clone(),
                sample_req(&session, before_exp, false),
                None,
                before_exp,
                false,
                || None,
            ),
            BeginApproval::Enqueued(_)
        ));
        assert!(queue.has_open(&session));

        // Liberação vencida (30 minutos exatos) é descartada.
        let queue2 = ApprovalQueue::default();
        queue2.insert_grant(
            ApprovalGrant {
                approval_id: "apr-exp2".into(),
                key: key.clone(),
                run_id: None,
                note: None,
                expires_at: now + APPROVAL_GRANT_TTL,
            },
            now,
        );
        let after_exp = now + APPROVAL_GRANT_TTL;
        assert!(matches!(
            queue2.begin_or_enqueue(
                key,
                sample_req(&session, after_exp, false),
                None,
                after_exp,
                false,
                || None,
            ),
            BeginApproval::Enqueued(_)
        ));
    }

    #[test]
    fn worker_approval_wait_pauses_clock_up_to_24h() {
        let start = Utc::now();
        let clock = Arc::new(ManualClock::new(start));
        let dir = TempDir::new().unwrap();
        let bus = Arc::new(SqliteBus::open(dir.path().join("octryx.db")).unwrap());
        let service = SessionService::new(
            bus,
            Arc::clone(&clock) as Arc<dyn octryx_bus::Clock>,
            dir.path().to_path_buf(),
        );
        let task_id = TaskId::new("TASK-1").unwrap();

        let guard = service.approval_wait(&task_id);
        clock.advance(ChronoDuration::hours(2));
        let intervals = service.guardrail_pause_intervals(None, &task_id);
        let history = TaskEpochHistory::from_task_events(&[], start)
            .with_pause_intervals(&intervals, clock.now());
        assert_eq!(history.paused_in_epoch, ChronoDuration::hours(2));
        assert_eq!(history.paused_in_round, ChronoDuration::hours(2));

        // Avança além de 24h com pedido ainda aberto: relógio só pausa até 24h.
        clock.advance(ChronoDuration::hours(24));
        let intervals_after = service.guardrail_pause_intervals(None, &task_id);
        let history_after = TaskEpochHistory::from_task_events(&[], start)
            .with_pause_intervals(&intervals_after, clock.now());
        assert_eq!(history_after.paused_in_epoch, ChronoDuration::hours(24));
        assert_eq!(
            (clock.now() - start) - history_after.paused_in_epoch,
            ChronoDuration::hours(2)
        );
        drop(guard);
    }

    #[tokio::test]
    async fn denial_stop_request_pauses_worker_clock_and_never_becomes_grant() {
        let start = Utc::now();
        let clock = Arc::new(ManualClock::new(start));
        let dir = TempDir::new().unwrap();
        let bus = Arc::new(SqliteBus::open(dir.path().join("octryx.db")).unwrap());
        let service = SessionService::new(
            bus,
            Arc::clone(&clock) as Arc<dyn octryx_bus::Clock>,
            dir.path().to_path_buf(),
        );
        let task_id = TaskId::new("TASK-1").unwrap();
        let session = SessionId::new("sess-stop").unwrap();
        let mut req = sample_req(&session, start, false);
        req.approval_id = "apr-stop".to_string();
        req.tool = DENIAL_STOP_TOOL.to_string();
        assert!(
            service
                .enqueue_denial_stop(SessionRole::Worker, None, req.clone(), Some(&task_id))
                .await
        );
        // Um só pedido de parada por sessão.
        assert!(
            !service
                .enqueue_denial_stop(SessionRole::Worker, None, req, Some(&task_id))
                .await
        );

        clock.advance(ChronoDuration::hours(2));
        let intervals = service.guardrail_pause_intervals(None, &task_id);
        let history = TaskEpochHistory::from_task_events(&[], start)
            .with_pause_intervals(&intervals, clock.now());
        assert_eq!(history.paused_in_round, ChronoDuration::hours(2));

        // Aprovar solta o relógio e não cria liberação de comando.
        service
            .approval_decide(ApprovalDecideParams {
                expected_late: None,
                approval_id: "apr-stop".to_string(),
                approve: true,
                note: None,
            })
            .await
            .unwrap();
        assert!(
            service
                .inner
                .approvals
                .state
                .lock()
                .unwrap()
                .grants
                .is_empty()
        );
        clock.advance(ChronoDuration::hours(1));
        let intervals = service.guardrail_pause_intervals(None, &task_id);
        let history = TaskEpochHistory::from_task_events(&[], start)
            .with_pause_intervals(&intervals, clock.now());
        assert_eq!(history.paused_in_round, ChronoDuration::hours(2));
    }

    #[test]
    fn deny_rule_always_beats_grant() {
        let policy = CommandPolicy::compile(&PolicyConfig::default()).unwrap();
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": { "command": "git push origin main" }
        });
        let eval = policy.evaluate_pre_tool_use(&payload, None);
        assert_eq!(eval.decision.action, HookAction::Deny);

        // Mesmo havendo uma liberação idêntica na fila, o fluxo só consulta a fila quando
        // a política devolve `Ask`; portanto `Deny` nunca é liberado e não consome o grant.
        let queue = ApprovalQueue::default();
        let now = Utc::now();
        let session = SessionId::new("sess-1").unwrap();
        let key = ApprovalKey::new(
            session,
            "Bash".into(),
            "git push origin main",
            "/repo".into(),
        );
        queue.insert_grant(
            ApprovalGrant {
                approval_id: "apr-deny-test".into(),
                key: key.clone(),
                run_id: None,
                note: None,
                expires_at: now + APPROVAL_GRANT_TTL,
            },
            now,
        );
        assert_ne!(eval.decision.action, HookAction::Ask);
        assert_eq!(queue.state.lock().unwrap().grants.len(), 1);
        assert_eq!(queue.state.lock().unwrap().grants[0].key, key);
    }
}

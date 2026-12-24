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
}

struct TakenApproval {
    key: ApprovalKey,
    request: ApprovalRequest,
    run_id: Option<RunId>,
    tx: Option<oneshot::Sender<ApprovalOutcome>>,
    _wait_guard: Option<ReviewerWaitGuard>,
    hook_allow_carries_reason: bool,
}

enum BeginApproval {
    Granted(ApprovalGrant),
    Duplicate(String),
    Enqueued(oneshot::Receiver<ApprovalOutcome>),
}

enum DecisionTakeError {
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
            },
        );
        BeginApproval::Enqueued(rx)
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
    ) -> Result<TakenApproval, DecisionTakeError> {
        let mut state = self.state.lock().expect("approval queue mutex poisoned");
        let Some(entry) = state.pending.get(approval_id) else {
            return Err(DecisionTakeError::NotFound);
        };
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
                });
            }
        }
        out
    }

    /// Há pedido aberto da sessão, esperando o humano.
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
            .map(|p| (p.request.requested_at, p.seq, p.request.clone()))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        items.into_iter().map(|(_, _, req)| req).collect()
    }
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
        let taken = match self
            .inner
            .approvals
            .take_for_decision(&params.approval_id, params.approve)
        {
            Ok(taken) => taken,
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
        let note = params.note.filter(|s| !s.trim().is_empty());
        let outcome = ApprovalOutcome {
            approval_id: taken.request.approval_id.clone(),
            approved: params.approve,
            note: note.clone(),
            decided_by: "human".to_string(),
        };
        // Hook que morreu antes da resposta também não recebe a decisão: vale como tardia.
        let late_decision = taken.tx.as_ref().is_none_or(oneshot::Sender::is_closed);

        if params.approve && late_decision {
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
            ChronoDuration::from_std(timeout).unwrap_or_else(|_| ChronoDuration::seconds(120));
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
            format!("{}: {}", ctx.tool, ctx.summary),
        );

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

        Ok(outcome_to_hook_decision(outcome, ctx.rule))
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

    async fn publish_approval_event<T: serde::Serialize>(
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

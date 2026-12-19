//! Fila de aprovação humana para comandos `ask` da política (L3, D26).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Duration as ChronoDuration;
use octryx_core::api::{
    ApprovalDecideParams, ApprovalListResult, ApprovalOutcome, ApprovalRequest, HookAction,
    HookDecision,
};
use octryx_core::{EventBuilder, EventId, Participant, RunId, SessionId, Subject, TaskId};
use tokio::sync::oneshot;
use tracing::warn;
use uuid::Uuid;

use crate::guardrails::dispatch_notification;
use crate::sessions::{SessionEntry, SessionError, SessionService};

struct PendingApproval {
    seq: u64,
    request: ApprovalRequest,
    run_id: Option<RunId>,
    tx: oneshot::Sender<ApprovalOutcome>,
}

type TakenApproval = (
    ApprovalRequest,
    Option<RunId>,
    oneshot::Sender<ApprovalOutcome>,
);

/// Fila concorrente de pedidos de aprovação humana pendentes no daemon.
#[derive(Default)]
pub(crate) struct ApprovalQueue {
    next_seq: AtomicU64,
    pending: Mutex<BTreeMap<String, PendingApproval>>,
}

impl ApprovalQueue {
    fn enqueue(
        &self,
        request: ApprovalRequest,
        run_id: Option<RunId>,
    ) -> oneshot::Receiver<ApprovalOutcome> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let id = request.approval_id.clone();
        self.pending
            .lock()
            .expect("approval queue mutex poisoned")
            .insert(
                id,
                PendingApproval {
                    seq,
                    request,
                    run_id,
                    tx,
                },
            );
        rx
    }

    fn take(&self, approval_id: &str) -> Option<TakenApproval> {
        self.pending
            .lock()
            .expect("approval queue mutex poisoned")
            .remove(approval_id)
            .map(|p| (p.request, p.run_id, p.tx))
    }

    fn take_matching<F>(&self, mut pred: F) -> Vec<TakenApproval>
    where
        F: FnMut(&PendingApproval) -> bool,
    {
        let mut guard = self.pending.lock().expect("approval queue mutex poisoned");
        let keys: Vec<String> = guard
            .iter()
            .filter(|(_, v)| pred(v))
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(p) = guard.remove(&key) {
                out.push((p.request, p.run_id, p.tx));
            }
        }
        out
    }

    fn list_ordered(&self) -> Vec<ApprovalRequest> {
        let guard = self.pending.lock().expect("approval queue mutex poisoned");
        let mut items: Vec<(chrono::DateTime<chrono::Utc>, u64, ApprovalRequest)> = guard
            .values()
            .map(|p| (p.request.requested_at, p.seq, p.request.clone()))
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        items.into_iter().map(|(_, _, req)| req).collect()
    }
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

    /// `approval.list`: lista pedidos pendentes do mais antigo para o mais novo.
    pub async fn approval_list(&self) -> Result<ApprovalListResult, SessionError> {
        Ok(ApprovalListResult {
            pending: self.inner.approvals.list_ordered(),
        })
    }

    /// `approval.decide`: aprova ou nega um pedido pendente, desbloqueando o `hook.report`.
    pub async fn approval_decide(
        &self,
        params: ApprovalDecideParams,
    ) -> Result<ApprovalOutcome, SessionError> {
        let Some((req, run_id, tx)) = self.inner.approvals.take(&params.approval_id) else {
            return Err(SessionError::ApprovalNotFound(params.approval_id));
        };
        let note = params.note.filter(|s| !s.trim().is_empty());
        let outcome = ApprovalOutcome {
            approval_id: req.approval_id.clone(),
            approved: params.approve,
            note,
            decided_by: "human".to_string(),
        };
        self.publish_approval_event(
            &req.approval_id,
            "decided",
            req.task_id.as_ref(),
            run_id.as_ref(),
            &outcome,
        )
        .await?;
        let _ = tx.send(outcome.clone());
        Ok(outcome)
    }

    pub(crate) async fn request_hook_approval(
        &self,
        entry: &SessionEntry,
        task_id: Option<TaskId>,
        tool: String,
        summary: String,
        rule: Option<String>,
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

        let req = ApprovalRequest {
            approval_id: approval_id.clone(),
            session_id: entry.id.clone(),
            role: entry.role,
            task_id: task_id.clone(),
            tool: tool.clone(),
            summary: summary.clone(),
            rule: rule.clone(),
            requested_at,
            expires_at,
        };

        let mut rx = self
            .inner
            .approvals
            .enqueue(req.clone(), entry.run_id.clone());

        self.publish_approval_event(
            &approval_id,
            "requested",
            task_id.as_ref(),
            entry.run_id.as_ref(),
            &req,
        )
        .await?;

        dispatch_notification(
            &entry.notify,
            "approval.requested",
            format!("Octryx: aprovação pedida ({})", entry.id),
            format!("{tool}: {summary}"),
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
                    rule,
                });
            }
            None => {
                if let Some((taken_req, run_id, _tx)) = self.inner.approvals.take(&approval_id) {
                    let expired = ApprovalOutcome {
                        approval_id: taken_req.approval_id.clone(),
                        approved: false,
                        note: Some("tempo limite de aprovação esgotado".to_string()),
                        decided_by: "timeout".to_string(),
                    };
                    self.publish_approval_event(
                        &taken_req.approval_id,
                        "expired",
                        taken_req.task_id.as_ref(),
                        run_id.as_ref(),
                        &expired,
                    )
                    .await?;
                    expired
                } else {
                    match rx.await {
                        Ok(outcome) => outcome,
                        Err(_) => {
                            return Ok(HookDecision {
                                action: HookAction::Deny,
                                reason: "pedido de aprovação cancelado".to_string(),
                                rule,
                            });
                        }
                    }
                }
            }
        };

        Ok(outcome_to_hook_decision(outcome, rule))
    }

    pub(crate) async fn deny_approvals_for_run(&self, run_id: &RunId, reason: &str) {
        let taken = self
            .inner
            .approvals
            .take_matching(|p| p.run_id.as_ref() == Some(run_id));
        self.deny_taken_approvals(taken, reason).await;
    }

    pub(crate) async fn deny_approvals_for_session(&self, session_id: &SessionId, reason: &str) {
        let taken = self
            .inner
            .approvals
            .take_matching(|p| p.request.session_id == *session_id);
        self.deny_taken_approvals(taken, reason).await;
    }

    pub(crate) async fn deny_all_approvals(&self, reason: &str) {
        let taken = self.inner.approvals.take_matching(|_| true);
        self.deny_taken_approvals(taken, reason).await;
    }

    async fn deny_taken_approvals(&self, taken: Vec<TakenApproval>, reason: &str) {
        for (req, run_id, tx) in taken {
            let outcome = ApprovalOutcome {
                approval_id: req.approval_id.clone(),
                approved: false,
                note: Some(reason.to_string()),
                decided_by: "core".to_string(),
            };
            if let Err(err) = self
                .publish_approval_event(
                    &req.approval_id,
                    "decided",
                    req.task_id.as_ref(),
                    run_id.as_ref(),
                    &outcome,
                )
                .await
            {
                warn!(
                    approval_id = %req.approval_id,
                    error = %err,
                    "falha ao publicar negação automática de aprovação"
                );
            }
            let _ = tx.send(outcome);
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

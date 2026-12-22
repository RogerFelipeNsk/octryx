//! Runtime instruction delivered after a human reopens a blocked task.

use crate::error::CoreServiceError;
use crate::runs::git_cmd_clean;
use crate::service::CoreService;
use crate::sessions::config_da_sessao;
use octryx_bus::BusError;
use octryx_core::{
    EventBuilder, EventId, Message, MessageKind, MessageRefs, Participant, RunId, SessionId,
    SessionRole, Subject, TaskId, TaskStatus, api::RunStatus,
};

use crate::sessions::{SessionError, SessionService};

impl SessionService {
    pub(crate) async fn resume_review_if_possible(
        &self,
        core: &CoreService,
        task_id: &TaskId,
        reason: Option<String>,
    ) -> Result<Option<(u64, u64)>, CoreServiceError> {
        let _lock = self.inner.task_spawn_lock.lock().await;
        let state = match core.get_task(task_id).await {
            Ok(state) => state,
            Err(_) => return Ok(None),
        };
        if state.status != TaskStatus::Escalated {
            return Ok(None);
        }
        let Some(run_id) = state.run_id.as_ref() else {
            return Ok(None);
        };
        if self.ensure_run_active(run_id).await.is_err() {
            return Ok(None);
        }
        let events = core.list_task_events(task_id).await?;
        let Some(escalated) = events.iter().rev().find(|e| e.event_type == "escalated") else {
            return Ok(None);
        };
        let is_checks_unavailable = match escalated.payload["guardrail"].as_str() {
            Some("checks_unavailable") => true,
            Some("invalid_verdict" | "reviewer_unavailable") => false,
            _ => return Ok(None),
        };
        let Some(index) = events.iter().rposition(|e| e.event_type == "submitted") else {
            return Ok(None);
        };
        let submitted = &events[index];
        let Some(commit) = submitted.payload["commit"].as_str() else {
            return Ok(None);
        };
        if !is_checks_unavailable
            && !events[index + 1..]
                .iter()
                .any(|e| e.event_type == "checks.passed" && e.payload["commit"] == commit)
        {
            return Ok(None);
        }
        // Uma task reatribuída deixa sessões antigas no registro: vale só o responsável atual.
        let Some(Participant::Agent(owner)) = state.assignee.as_ref() else {
            return Ok(None);
        };
        let Ok(owner) = SessionId::new(owner.clone()) else {
            return Ok(None);
        };
        let owner = self.resolve_latest_session_id(&owner);
        let worker = {
            let entries = self.inner.entries.read().expect("entries rwlock poisoned");
            entries.get(&owner).cloned()
        };
        let Some(worker) = worker.filter(|entry| {
            entry.role == SessionRole::Worker
                && entry.run_id.as_ref() == Some(run_id)
                && (!is_checks_unavailable || !entry.is_exited())
        }) else {
            return Ok(None);
        };
        let workdir = &worker.spec.workdir;
        if !workdir.is_dir() {
            return Ok(None);
        }
        let git = |args: &[&str]| {
            // O worker controla o worktree: o Git do daemon não executa o fsmonitor dele.
            git_cmd_clean(workdir)
                .args(["-c", "core.fsmonitor=false"])
                .args(args)
                .output()
                .ok()
                .filter(|o| o.status.success())
        };
        let Some(head) = git(&["rev-parse", "HEAD"]) else {
            return Ok(None);
        };
        if String::from_utf8_lossy(&head.stdout).trim() != commit {
            return Ok(None);
        }
        let Some(status) = git(&["status", "--porcelain", "--untracked-files=no"]) else {
            return Ok(None);
        };
        if !status.stdout.is_empty() {
            return Ok(None);
        }
        let cfg = config_da_sessao(&self.inner.data_dir, &worker)
            .map_err(|err| crate::error::CoreServiceError::Config(err.to_string()))?;
        let summary = submitted.payload["summary"].as_str().map(str::to_owned);
        let result = if is_checks_unavailable {
            core.resume_task_checks(task_id.clone(), reason).await?
        } else {
            core.resume_task_review(task_id.clone(), reason).await?
        };
        let next = core.get_task(task_id).await?;
        {
            let runs = self.inner.runs.read().expect("runs rwlock poisoned");
            if runs
                .get(run_id)
                .is_some_and(|run| run.status == RunStatus::Active)
            {
                self.spawn_pending_cycle(
                    &next,
                    run_id,
                    (&worker.id, workdir),
                    cfg,
                    &worker.inherited_env,
                    (commit.to_string(), summary, submitted.id),
                );
            }
        }
        let outcome = if is_checks_unavailable {
            "reaberta só para refazer os checks e a revisão"
        } else {
            "reaberta só para refazer a revisão"
        };
        self.notify_lead_task_outcome(
            &worker.id,
            task_id,
            outcome,
            &format!("commit {commit}; não suba worker"),
        )
        .await;
        Ok(Some(result))
    }

    /// Envia a instrução runtime da retomada ao worker vivo ou, se não houver, ao lead da run.
    pub async fn notify_task_resumed(
        &self,
        task_id: &TaskId,
        run_id: Option<&RunId>,
        reason: Option<&str>,
    ) -> Result<bool, SessionError> {
        let destination = {
            let entries = self.inner.entries.read().expect("entries rwlock poisoned");
            let matching_workers: Vec<_> = entries
                .values()
                .filter(|entry| {
                    entry.role == SessionRole::Worker
                        && entry
                            .info
                            .lock()
                            .expect("session info mutex poisoned")
                            .task_id
                            .as_ref()
                            == Some(task_id)
                })
                .collect();
            matching_workers
                .iter()
                .find(|entry| !entry.is_exited())
                .map(|entry| (entry.id.clone(), true))
                .or_else(|| {
                    matching_workers
                        .iter()
                        .filter_map(|entry| entry.lead_session_id.as_ref())
                        .find_map(|lead_id| {
                            entries.get(lead_id).and_then(|lead| {
                                (!lead.is_exited()).then(|| (lead.id.clone(), false))
                            })
                        })
                })
                .or_else(|| {
                    entries.values().find_map(|entry| {
                        (entry.role == SessionRole::Lead
                            && !entry.is_exited()
                            && run_id.is_some_and(|rid| entry.run_id.as_ref() == Some(rid)))
                        .then(|| (entry.id.clone(), false))
                    })
                })
        };
        let Some((destination, worker_live)) = destination else {
            return Ok(false);
        };
        let mut body = format!(
            "Task {task_id} reaberta pelo humano: {}. Continue a partir do estado atual do worktree.",
            reason.unwrap_or("sem motivo informado")
        );
        if !worker_live {
            body.push_str(&format!(
                " Para continuar a task, chame spawn_agent com a mesma task: task_id={task_id}."
            ));
        }
        let recipient = Participant::Agent(destination.as_str().to_string());
        let message = Message {
            kind: MessageKind::Info,
            to: recipient.clone(),
            body,
            refs: Some(MessageRefs {
                task_id: Some(task_id.clone()),
                files: Vec::new(),
            }),
            expects_reply: false,
        };
        let subject =
            Subject::msg(&recipient).map_err(|err| SessionError::InvalidParams(err.to_string()))?;
        let event = EventBuilder::new(subject, "message")
            .payload(serde_json::to_value(message).map_err(BusError::Serialization)?)
            .build_with_source(Participant::Core, EventId::new(), self.inner.clock.now());
        self.inner.bus.publish(event).await?;
        Ok(true)
    }
}

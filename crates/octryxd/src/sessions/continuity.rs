//! Continuidade de workers Kiro. Uma saída de processo nunca é um veredito.
use super::*;

// A época só é renovada por início de tarefa ou retomada humana da tarefa.
// Recriar o PTY ou retomar a run não renova o prazo.
pub(super) fn absolute_deadline(history: &TaskEpochHistory, total_minutes: u32) -> DateTime<Utc> {
    history.epoch_started_at
        + ChronoDuration::minutes(i64::from(total_minutes.max(1)))
        + crate::approvals::APPROVAL_WAIT_MAX_DURATION
}

pub(super) fn expired(
    now: DateTime<Utc>,
    deadline: DateTime<Utc>,
    round: u32,
) -> Option<GuardrailAction> {
    (now>=deadline).then(||GuardrailAction::Block(TaskGuardrailPayload{
        guardrail:"absolute_timeout".into(),round,
        reason:"prazo absoluto da tarefa Kiro esgotado. Confira a branch e retome a tarefa manualmente se necessário".into()
    }))
}

fn current_branch(workdir: &std::path::Path) -> Option<String> {
    // Não usar o repositório pai quando o worktree tiver desaparecido.
    if !workdir.join(".git").exists() {
        return None;
    }
    let output = git_cmd(workdir)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        std::str::from_utf8(&output.stdout)
            .ok()?
            .trim()
            .strip_prefix("refs/heads/")?
            .to_owned(),
    )
}

#[derive(Default)]
pub(super) struct TerminalWait {
    pub(super) deadline: Option<Instant>,
    started: Option<Instant>,
    used: Duration,
    expired: bool,
    guard: Option<ReviewerWaitGuard>,
}

impl TerminalWait {
    fn remaining(&self) -> Duration {
        crate::approvals::APPROVAL_WAIT_MAX_DURATION
            .to_std()
            .expect("positive cap")
            .saturating_sub(self.used)
            .saturating_sub(self.started.map_or(Duration::ZERO, |t| t.elapsed()))
    }

    pub(super) fn observe(
        &mut self,
        state: SessionState,
        tid: Option<&TaskId>,
        entry: &SessionEntry,
        inner: &Weak<SessionServiceInner>,
    ) {
        if state != SessionState::NeedsAttention {
            self.finish(entry);
        } else if !self.expired
            && self.started.is_none()
            && let (Some(tid), Some(inner)) = (tid, inner.upgrade())
        {
            let svc = SessionService { inner };
            self.deadline = Some(Instant::now() + self.remaining());
            self.started = Some(Instant::now());
            self.guard = Some(svc.approval_wait(tid));
            entry.mark("terminal_wait");
            entry.activity_notify.notify_one();
        }
    }

    pub(super) fn expire(&mut self, entry: &SessionEntry) {
        self.expired = true;
        self.finish(entry);
    }

    pub(super) fn finish(&mut self, entry: &SessionEntry) {
        if let Some(start) = self.started.take() {
            self.used += start.elapsed();
            self.guard.take();
            self.deadline = None;
            entry.mark("terminal_end");
            entry.activity_notify.notify_one();
        }
    }

    pub(super) async fn budget(
        &self,
        entry: &SessionEntry,
        inner: &Weak<SessionServiceInner>,
        tid: Option<&TaskId>,
    ) -> String {
        let cap = self.remaining().as_secs();
        let fallback = format!("Até {cap} s restantes de espera humana.");
        let (Some(inner), Some(tid)) = (inner.upgrade(), tid) else {
            return fallback;
        };
        let svc = SessionService { inner };
        let core = CoreService::with_clock(svc.inner.bus.clone(), svc.inner.clock.clone());
        let Ok(state) = core.get_task(tid).await else {
            return fallback;
        };
        let Some(task) = state.contract else {
            return fallback;
        };
        let Ok(events) = core.list_task_events(tid).await else {
            return fallback;
        };
        let now = svc.inner.clock.now();
        let intervals = svc.guardrail_pause_intervals(entry.run_id.as_ref(), tid);
        let history = TaskEpochHistory::from_task_events(&events, state.created_at)
            .with_pause_intervals(&intervals, now);
        let limit = i64::from(task.limits.max_minutes.min(entry.guardrails.max_minutes)) * 60;
        let absolute = (absolute_deadline(
            &history,
            task.limits
                .max_total_minutes
                .min(entry.guardrails.max_total_minutes),
        ) - now)
            .num_seconds()
            .max(0);
        let cap = cap.min(absolute as u64);
        let active = (now - history.round_started_at - history.paused_in_round)
            .num_seconds()
            .max(0);
        format!(
            "{} s restantes de execução na rodada. Espera humana limitada a mais {cap} s nesta sessão. Prazo absoluto em {absolute} s.",
            (limit - active).max(0)
        )
    }
}

impl SessionService {
    /// A sessão pode ter saído antes da captura do manifesto. Não há SessionEntry
    /// após reinício. Confira a projeção persistida e use a revisão do snapshot.
    pub(crate) async fn reconcile_missing_kiro(
        &self,
        core: &CoreService,
        task: &octryx_core::TaskState,
        lead: &SessionId,
    ) {
        if task.status != TaskStatus::InProgress {
            return;
        }
        let Some(Participant::Agent(owner)) = &task.assignee else {
            return;
        };
        let Ok(owner) = SessionId::new(owner.clone()) else {
            return;
        };
        let sid = self.resolve_latest_session_id(&owner);
        let Ok(Some(info)) = self.inner.bus.get_session(&sid).await else {
            return;
        };
        if info.adapter != "kiro"
            || info.role != SessionRole::Worker
            || !info.state.is_exited()
            || info.task_id.as_ref() != Some(&task.task_id)
        {
            return;
        }
        if core
            .block_exited_worker(task.clone(), "missing_worker_on_resume")
            .await
            .is_err()
        {
            return;
        }
        let tid = &task.task_id;
        let branch = tokio::task::spawn_blocking(move || current_branch(&info.workdir))
            .await
            .ok()
            .flatten();
        let branch = branch
            .as_deref()
            .unwrap_or("indisponível, confira o worktree");
        self.publish_runtime_message(lead,Some(tid),format!("Task {tid} bloqueada sem worker na retomada. Branch {branch}. Preserve o worktree. O humano pode usar octryx task resume {tid} e escolher o worker. O contexto nativo não é garantido.")).await;
    }

    // A devolução de checks ou revisão pode ocorrer depois da saída, ou enquanto
    // o supervisor termina a entrega. Em ambos os casos a transição usa CAS.
    pub(crate) async fn reconcile_kiro_feedback(&self, id: &SessionId, tid: &TaskId) -> bool {
        let Some(entry) = self.inner.entries.read().expect("entries").get(id).cloned() else {
            return false;
        };
        if entry.adapter.id() != "kiro"
            || !(entry.is_exited()
                || entry
                    .pty
                    .get()
                    .is_some_and(|p| matches!(p.try_wait(), Ok(Some(_)))))
        {
            return false;
        }
        self.block_if_owned(&entry, tid, "feedback_without_worker")
            .await
    }

    async fn owns_active_task(
        &self,
        entry: &SessionEntry,
        tid: &TaskId,
    ) -> Option<octryx_core::TaskState> {
        if entry.is_pausing() || self.is_run_pausing_or_paused(entry.run_id.as_ref()) {
            return None;
        }
        let task = self.inner.bus.get_task_state(tid).await.ok()??;
        let Some(Participant::Agent(owner)) = &task.assignee else {
            return None;
        };
        let owner = SessionId::new(owner.clone()).ok()?;
        (task.status == TaskStatus::InProgress
            && self.resolve_latest_session_id(&owner) == entry.id)
            .then_some(task)
    }

    pub(super) async fn block_if_owned(
        &self,
        entry: &SessionEntry,
        tid: &TaskId,
        guardrail: &str,
    ) -> bool {
        let Some(state) = self.owns_active_task(entry, tid).await else {
            return false;
        };
        let core = CoreService::with_clock(self.inner.bus.clone(), self.inner.clock.clone());
        // A revisão do mesmo snapshot protege uma entrega ou reatribuição concorrente.
        if core.block_exited_worker(state, guardrail).await.is_err() {
            return false;
        }
        let workdir = entry.spec.workdir.clone();
        let branch = tokio::task::spawn_blocking(move || current_branch(&workdir))
            .await
            .ok()
            .flatten();
        let branch = branch
            .as_deref()
            .unwrap_or("indisponível, confira o worktree");
        let reason = match guardrail {
            "terminal_timeout" => "espera humana esgotada sem entrega",
            "feedback_without_worker" => "entrega devolvida para correção sem worker ativo",
            _ => "saída do processo sem entrega",
        };
        let body = format!(
            "Task {tid} bloqueada por {reason}. Branch {branch}. O humano pode usar octryx task resume {tid}. Preserve o worktree. Uma nova sessão não garante o contexto nativo. Aguarde autorização humana para trocar o worker."
        );
        if let Some(lead) = &entry.lead_session_id {
            self.publish_runtime_message(lead, Some(tid), body.clone())
                .await;
        }
        dispatch_notification(
            &entry.notify,
            "blocked",
            "Octryx: worker sem entrega",
            &body,
        );
        true
    }

    pub(super) async fn reconcile_kiro_exit(
        &self,
        entry: &SessionEntry,
        tid: &TaskId,
        token: &str,
        code: Option<i32>,
    ) {
        entry.mark(match code {
            Some(0) => "exit_zero",
            Some(_) => "exit_error",
            None => "exit_no_code",
        });
        let reason = entry
            .end_reason_override
            .lock()
            .expect("exit reason")
            .clone();
        if reason.as_deref().is_some_and(|r| r != "killed")
            || self.owns_active_task(entry, tid).await.is_none()
        {
            return;
        }
        if reason.is_none()
            && code == Some(0)
            && let Ok(Some(commit)) = auto_submit_commit(self, tid, &entry.spec.workdir).await
        {
            let params = TaskSignalParams {
                token: token.into(),
                signal: TaskSignal::Submitted {
                    commit,
                    summary: Some("commit detectado ao encerrar o worker".into()),
                },
            };
            if self.task_signal(params).await.is_ok() {
                return;
            }
        }
        let _submit = entry.submitting.lock().await;
        self.block_if_owned(entry, tid, "worker_exited").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absolute_budget_survives_reconstruction_and_long_pause() {
        let start = Utc::now();
        let now = start + ChronoDuration::minutes(45);
        let original = TaskEpochHistory::from_task_events(&[], start)
            .with_pause_intervals(&[(start + ChronoDuration::seconds(318), Some(now))], now);
        assert_eq!(
            now - original.round_started_at - original.paused_in_round,
            ChronoDuration::seconds(318)
        );
        let deadline = absolute_deadline(&original, 45);
        assert_eq!(deadline - now, ChronoDuration::hours(24));
        let restored = TaskEpochHistory::from_task_events(&[], start);
        assert_eq!(absolute_deadline(&restored, 45), deadline);
        assert!(expired(deadline - ChronoDuration::seconds(1), deadline, 1).is_none());
        assert!(matches!(
            expired(deadline, deadline, 1),
            Some(GuardrailAction::Block(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_terminal_wait_cannot_extend_the_cap() {
        let mut timer = TerminalWait {
            started: Some(Instant::now()),
            ..Default::default()
        };
        tokio::time::advance(Duration::from_secs(2382)).await;
        assert_eq!(timer.remaining().as_secs(), 86400 - 2382);
        timer.used = timer.started.take().unwrap().elapsed();
        tokio::time::advance(Duration::from_secs(30)).await;
        timer.started = Some(Instant::now());
        tokio::time::advance(Duration::from_secs(86400 - 2382)).await;
        assert_eq!(timer.remaining(), Duration::ZERO);
    }
}

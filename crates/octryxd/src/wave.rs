//! Resumo de retomada derivado das projeções e dos eventos, sem alterar o histórico.
use octryx_bus::Delivery;
use octryx_core::api::{AgentStatusParams, AgentStatusResult, TokenParams, WaveSummary, WaveTask};
use octryx_core::{Participant, RunId, SessionRole, TaskId, TaskState, TaskStatus};
use serde::Serialize;

use crate::sessions::SessionEntry;
use crate::{CoreService, SessionError, SessionService};

const PAGE_SIZE: usize = 4;

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum StatusWithSummary {
    Sessions(AgentStatusResult),
    Summary {
        run_id: RunId,
        wave_summary: Option<WaveSummary>,
    },
}

pub(crate) fn new_approvals(deliveries: &[Delivery]) -> Vec<TaskId> {
    deliveries
        .iter()
        .filter(|d| {
            d.attempt == 1
                && d.event.source == Participant::Core
                && d.event.payload["kind"] == "artifact"
        })
        .filter_map(|d| d.event.task_id.clone())
        .collect()
}

impl SessionService {
    pub(crate) async fn status_with_summary(
        &self,
        params: AgentStatusParams,
    ) -> Result<StatusWithSummary, SessionError> {
        if params.summary {
            let entry = self.authenticate(&params.token)?;
            entry.ensure_tool(octryx_core::api::tools::STATUS)?;
            let run = entry
                .run_id
                .as_ref()
                .filter(|_| entry.role == SessionRole::Lead)
                .ok_or_else(|| {
                    SessionError::Forbidden("resumo disponível apenas ao lead da run".into())
                })?;
            return Ok(StatusWithSummary::Summary {
                run_id: run.clone(),
                wave_summary: self
                    .wave_page(run, params.offset.unwrap_or_default(), None)
                    .await?,
            });
        }
        if params.offset.is_some() {
            return Err(SessionError::InvalidParams(
                "offset requer summary=true".into(),
            ));
        }
        self.agent_status(TokenParams {
            token: params.token,
        })
        .await
        .map(StatusWithSummary::Sessions)
    }

    pub(crate) async fn completed_wave(
        &self,
        entry: &SessionEntry,
        approvals: &[TaskId],
    ) -> Option<WaveSummary> {
        if approvals.is_empty() || entry.role != SessionRole::Lead {
            return None;
        }
        // Uma falha na leitura do histórico nunca deve impedir a entrega do aviso.
        match self
            .wave_page(entry.run_id.as_ref()?, 0, Some(approvals))
            .await
        {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error,"não foi possível gerar resumo da onda");
                None
            }
        }
    }

    async fn wave_page(
        &self,
        run: &RunId,
        offset: usize,
        approvals: Option<&[TaskId]>,
    ) -> Result<Option<WaveSummary>, SessionError> {
        let core = CoreService::with_clock(self.inner.bus.clone(), self.inner.clock.clone());
        let mut tasks = Vec::new();
        for id in core.list_all_task_ids().await? {
            if let Some(task) = self.inner.bus.get_task_state(&id).await?
                && task.run_id.as_ref() == Some(run)
            {
                tasks.push(task);
            }
        }
        tasks.sort_unstable_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.task_id.as_str().cmp(b.task_id.as_str()))
        });
        let pending = tasks
            .iter()
            .filter(|task| !task.status.is_terminal())
            .count();
        if let Some(ids) = approvals
            && (pending != 0
                || !tasks
                    .iter()
                    .find(|t| t.status == TaskStatus::Approved)
                    .is_some_and(|t| ids.contains(&t.task_id)))
        {
            return Ok(None);
        }
        let total = tasks.len();
        if offset > total {
            return Err(SessionError::InvalidParams("offset fora do resumo".into()));
        }
        let next_action = if tasks
            .iter()
            .any(|t| matches!(t.status, TaskStatus::Blocked | TaskStatus::Escalated))
        {
            "Solicite decisão humana sobre bloqueios e escaladas."
        } else if pending > 0 {
            "Acompanhe as tarefas pendentes."
        } else if tasks.iter().any(|t| t.status == TaskStatus::Approved) {
            "Apresente os commits aprovados ao humano para decidir o merge."
        } else {
            "Confirme o próximo objetivo com o humano."
        };
        let mut page = Vec::new();
        for task in tasks.into_iter().skip(offset).take(PAGE_SIZE) {
            page.push(wave_task(&core, run, task).await?);
        }
        let next = offset + page.len();
        Ok(Some(WaveSummary {
            total,
            pending,
            tasks: page,
            next_offset: (next < total).then_some(next),
            next_action: next_action.into(),
        }))
    }
}

async fn wave_task(
    core: &CoreService,
    run: &RunId,
    task: TaskState,
) -> Result<WaveTask, SessionError> {
    let events = core.list_task_events(&task.task_id).await?;
    let mut commit = None;
    let mut checks_passed = None;
    for event in events.iter().filter(|e| {
        e.run_id.as_ref() == Some(run)
            && e.source == Participant::Core
            && e.task_id.as_ref() == Some(&task.task_id)
    }) {
        match event.event_type.as_str() {
            "submitted" => {
                commit = event.payload["commit"].as_str().map(str::to_owned);
                checks_passed = None;
            }
            "checks.passed" | "checks.failed"
                if commit.is_some() && event.payload["commit"].as_str() == commit.as_deref() =>
            {
                checks_passed = Some(event.event_type == "checks.passed");
            }
            _ => {}
        }
    }
    Ok(WaveTask {
        task_id: task.task_id,
        status: task.status,
        round: task.round,
        commit,
        checks_passed,
        untrusted_goal: task.contract.map(|c| c.goal.chars().take(120).collect()),
    })
}

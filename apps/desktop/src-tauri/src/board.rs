use super::*;
use chrono::{DateTime, Utc};
use octryx_core::{
    SessionRole, SessionState, TaskStatus,
    api::{ApprovalListResult, METHOD_APPROVAL_LIST},
};
use serde::Deserialize;
use serde_json::json;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Activity {
    last_signal: Option<String>,
    signal_age_ms: Option<u64>,
    pty_age_ms: Option<u64>,
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Agent {
    id: String,
    role: SessionRole,
    profile: String,
    model: Option<String>,
    task_id: Option<String>,
    state: SessionState,
    activity: Option<Activity>,
}
#[derive(Serialize, Deserialize, Debug, PartialEq)]
struct Job {
    id: String,
    status: TaskStatus,
    orphan: bool,
    round: u64,
    owner: Option<String>,
}
#[derive(Deserialize)]
struct Inspection {
    run_id: String,
    status: RunStatus,
    sessions: Vec<Agent>,
    tasks: Vec<Job>,
}
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Row {
    id: String,
    path: String,
    pub status: RunStatus,
    agents: Vec<Agent>,
    tasks: Vec<Job>,
    paused_at: Option<DateTime<Utc>>,
    profile: Option<String>,
    unconfined: bool,
    checkpoint_tasks: Vec<String>,
}

#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Board {
    pub runs: Vec<Row>,
    pub approvals: Vec<octryx_core::api::ApprovalRequest>,
}

pub(super) async fn snapshot(dir: &Path) -> Result<Board, Failure> {
    let mut client = connect(dir).await?;
    let runs = list_runs(&mut client)
        .await
        .map_err(|_| Failure::Protocol)?;
    let mut rows = Vec::new();
    for info in runs {
        let mut agents = vec![];
        let mut tasks = vec![];
        if !matches!(info.status, RunStatus::Ended | RunStatus::Paused) {
            let inspection: Inspection = serde_json::from_value(
                client
                    .call("run.inspect", json!({"run_id":info.run_id}))
                    .await
                    .map_err(|_| Failure::Protocol)?,
            )
            .map_err(|_| Failure::Protocol)?;
            if inspection.run_id != info.run_id.as_str() || inspection.status != info.status {
                return Err(Failure::Changed);
            }
            agents = inspection
                .sessions
                .into_iter()
                .filter(|a| {
                    !a.state.is_exited() && info.sessions.iter().any(|s| s.as_str() == a.id)
                })
                .collect();
            tasks = inspection
                .tasks
                .into_iter()
                .filter(|t| !t.status.is_terminal())
                .collect();
        }
        let m = info.manifest.as_ref();
        rows.push(Row {
            id: info.run_id.to_string(),
            path: info.workdir.to_string_lossy().into_owned(),
            status: info.status,
            agents,
            tasks,
            paused_at: m.map(|c| c.paused_at),
            profile: m.map(|c| c.lead.profile.clone()),
            unconfined: info.lead_no_sandbox,
            checkpoint_tasks: m
                .into_iter()
                .flat_map(|c| std::iter::once(&c.lead).chain(&c.sessions))
                .filter_map(|a| a.task_id.as_ref().map(ToString::to_string))
                .collect(),
        });
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.paused_at));
    let mut list: ApprovalListResult = serde_json::from_value(
        client
            .call(METHOD_APPROVAL_LIST, json!({}))
            .await
            .map_err(|_| Failure::Protocol)?,
    )
    .map_err(|_| Failure::Protocol)?;
    list.pending.sort_by_key(|a| a.expires_at);
    Ok(Board {
        runs: rows,
        approvals: list.pending,
    })
}

impl Board {
    pub(super) fn notice_ids(&self) -> std::collections::HashSet<String> {
        let mut ids: std::collections::HashSet<_> = self
            .approvals
            .iter()
            .map(|a| format!("approval/{}", a.approval_id))
            .collect();
        for r in &self.runs {
            for a in &r.agents {
                if a.state == SessionState::NeedsAttention
                    && !self.approvals.iter().any(|p| p.session_id.as_str() == a.id)
                {
                    ids.insert(format!("agent/{}/{}", r.id, a.id));
                }
            }
            for t in &r.tasks {
                if t.orphan || matches!(t.status, TaskStatus::Blocked | TaskStatus::Escalated) {
                    ids.insert(format!("task/{}/{}", r.id, t.id));
                }
            }
        }
        ids
    }
}

//! Central local. Cada leitura substitui o quadro inteiro, inclusive após reconexão.
use crate::{ControlClient, list_runs, run_status_label};
use anyhow::Result;
use chrono::{DateTime, Utc};
use octryx_core::{
    SessionRole, SessionState, TaskStatus,
    api::{METHOD_APPROVAL_LIST, RunStatus},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    io::{self, IsTerminal},
    path::Path,
    time::Duration,
};
use tokio::time::timeout;
use unicode_width::UnicodeWidthChar;

mod actions;
mod paused;
use paused::Pause;
mod ui;

// Somente os campos necessários. Nunca repassar a resposta RPC inteira ao terminal.
#[derive(Deserialize, Serialize)]
struct Approval {
    approval_id: String,
    session_id: String,
    task_id: Option<String>,
    expires_at: DateTime<Utc>,
    #[serde(default)]
    waiting_decision: bool,
}
#[derive(Deserialize)]
struct Requests {
    pending: Vec<Approval>,
}

#[derive(Deserialize, Serialize)]
struct Activity {
    last_signal: Option<String>,
    signal_age_ms: Option<u64>,
    pty_age_ms: Option<u64>,
}
#[derive(Deserialize, Serialize)]
struct Agent {
    id: String,
    role: SessionRole,
    profile: String,
    state: SessionState,
    activity: Option<Activity>,
}
#[derive(Deserialize, Serialize)]
struct Job {
    id: String,
    status: TaskStatus,
    round: u64,
    orphan: bool,
}
#[derive(Deserialize, Serialize)]
struct Run {
    #[serde(default)]
    project: String,
    run_id: String,
    status: RunStatus,
    lead: String,
    sessions: Vec<Agent>,
    tasks: Vec<Job>,
}
#[derive(Serialize)]
struct Board {
    #[serde(skip)]
    paused: Vec<Pause>,
    #[serde(skip)]
    ended: Vec<Row>,
    runs: Vec<Run>,
    approvals: Vec<Approval>,
}

async fn fetch(dir: &Path) -> Result<Board> {
    let mut client = ControlClient::connect(dir).await?;
    let mut runs = Vec::new();
    let mut paused = Vec::new();
    let mut ended = Vec::new();
    for info in list_runs(&mut client).await? {
        let project = info
            .workdir
            .file_name()
            .unwrap_or(info.workdir.as_os_str())
            .to_string_lossy()
            .into_owned();
        if info.status == RunStatus::Ended {
            ended.push(Row::new(
                Target::Run(info.run_id.to_string(), RunStatus::Ended),
                format!(
                    "Encerrada  ·  {project}  ·  {}  lead {}",
                    info.run_id, info.lead_session_id
                ),
            ));
            continue;
        }
        // Inspecionar todo o histórico de cada pausa pode exceder o prazo da coleta.
        if info.status == RunStatus::Paused {
            paused.push(Pause::from_info(&info));
            runs.push(Run {
                project,
                run_id: info.run_id.to_string(),
                status: info.status,
                lead: info.lead_session_id.to_string(),
                sessions: Vec::new(),
                tasks: Vec::new(),
            });
            continue;
        }
        let mut run: Run = serde_json::from_value(
            client
                .call("run.inspect", json!({"run_id":info.run_id}))
                .await?,
        )?;
        if run.status == RunStatus::Ended {
            continue;
        }
        run.project = project;
        run.sessions
            .retain(|s| !s.state.is_exited() && info.sessions.iter().any(|id| id.as_str() == s.id));
        run.tasks.retain(|t| !t.status.is_terminal());
        runs.push(run);
    }
    runs.sort_by_key(|r| {
        (
            r.status == RunStatus::Paused,
            r.project.clone(),
            r.run_id.clone(),
        )
    });
    let Requests { mut pending } =
        serde_json::from_value(client.call(METHOD_APPROVAL_LIST, json!({})).await?)?;
    pending.sort_by_key(|a| a.expires_at);
    paused.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| b.at.cmp(&a.at)));
    ended.sort_by(|a, b| a.text.cmp(&b.text));
    Ok(Board {
        paused,
        ended,
        runs,
        approvals: pending,
    })
}

fn agent_line(s: &Agent) -> String {
    let mut line = format!("{}  {:?} / {}  {}", s.state, s.role, s.profile, s.id);
    if let Some(a) = &s.activity {
        if let (Some(signal), Some(ms)) = (&a.last_signal, a.signal_age_ms) {
            line.push_str(&format!("  {signal} há {}s", ms / 1000));
        }
        if let Some(ms) = a.pty_age_ms {
            line.push_str(&format!("  PTY há {}s", ms / 1000));
        }
    }
    line
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Approval(String, String),
    Session(String, String),
    Task(String, String),
    Run(String, RunStatus),
    History(String),
    Paused(Pause),
}

struct Row {
    target: Target,
    text: String,
}
impl Row {
    fn compact(&self) -> String {
        let mut text = self.text.clone();
        for word in self.text.split_whitespace() {
            if word.len() > 16
                && ["run-sess-", "sess-", "apr-"]
                    .iter()
                    .any(|prefix| word.starts_with(prefix))
            {
                text = text.replace(word, &paused::short(word));
            }
        }
        text
    }
    fn new(target: Target, text: String) -> Self {
        Self { target, text }
    }
}

impl Board {
    fn lines(&self, now: DateTime<Utc>) -> (Vec<Row>, Vec<Row>) {
        let mut queue = Vec::new();
        let mut team = Vec::new();
        for a in &self.approvals {
            let owner = self
                .runs
                .iter()
                .find(|r| r.sessions.iter().any(|s| s.id == a.session_id));
            let project = owner.map_or("sem run ativa", |r| r.project.as_str());
            let deadline = if a.waiting_decision || a.expires_at <= now {
                "hook expirado · decisão pendente".to_owned()
            } else {
                format!("hook em {}s", (a.expires_at - now).num_seconds())
            };
            queue.push(Row::new(
                Target::Approval(a.approval_id.clone(), a.session_id.clone()),
                format!(
                    "! {project}  {deadline}  {}  pedido {}  tarefa {}",
                    a.session_id,
                    a.approval_id,
                    a.task_id.as_deref().unwrap_or("—")
                ),
            ));
        }
        for r in &self.runs {
            team.push(Row::new(
                Target::Run(r.run_id.clone(), r.status),
                format!(
                    "◆ {}  {}  {}  lead {}",
                    r.project,
                    run_status_label(r.status),
                    r.run_id,
                    r.lead
                ),
            ));
            for s in &r.sessions {
                let line = agent_line(s);
                if s.state == SessionState::NeedsAttention
                    && !self.approvals.iter().any(|a| a.session_id == s.id)
                {
                    queue.push(Row::new(
                        Target::Session(r.run_id.clone(), s.id.clone()),
                        format!("! {}  {line}  run {}", r.project, r.run_id),
                    ));
                }
                team.push(Row::new(
                    Target::Session(r.run_id.clone(), s.id.clone()),
                    format!("  {line}"),
                ));
            }
            for t in &r.tasks {
                let line = format!(
                    "{}{:?}  {}  rodada {}",
                    if t.orphan { "sem worker · " } else { "" },
                    t.status,
                    t.id,
                    t.round
                );
                if t.orphan || matches!(t.status, TaskStatus::Blocked | TaskStatus::Escalated) {
                    queue.push(Row::new(
                        Target::Task(r.run_id.clone(), t.id.clone()),
                        format!("! {}  {line}  run {}", r.project, r.run_id),
                    ));
                }
                team.push(Row::new(
                    Target::Task(r.run_id.clone(), t.id.clone()),
                    format!("    {line}"),
                ));
            }
        }
        (queue, team)
    }
}

fn clip(line: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for mut c in line.chars() {
        if c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
            c = '�';
        }
        let w = c.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        used += w;
        out.push(c);
    }
    out
}

fn wrap(lines: Vec<String>, width: usize) -> Vec<String> {
    if width < 6 {
        return lines;
    }
    let mut rows = Vec::new();
    for line in lines {
        let mut row = String::new();
        let mut used = 0;
        for c in clip(&line, usize::MAX).chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width {
                rows.push(row);
                row = "    ".into();
                used = 4;
            }
            row.push(c);
            used += w;
        }
        rows.push(row);
    }
    rows
}

pub async fn run(dir: &Path, once: bool, json: bool, bell: bool) -> Result<()> {
    if once || json || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        let board = timeout(Duration::from_secs(15), fetch(dir)).await??;
        if json {
            println!("{}", serde_json::to_string_pretty(&board)?);
        } else {
            let (queue, team) = board.lines(Utc::now());
            println!(
                "OCTRYX  ·  {} runs  ·  {} pendências",
                board.runs.len(),
                queue.len()
            );
            for line in queue.iter().chain(&team) {
                println!("{}", clip(&line.text, usize::MAX));
            }
        }
        return Ok(());
    }
    ui::run(dir, bell).await
}

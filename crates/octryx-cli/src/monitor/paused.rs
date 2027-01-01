use super::{ControlClient, Result, Row, Target, actions, list_runs};
use anyhow::{Context, ensure};
use chrono::{DateTime, Local, Utc};
use octryx_core::api::{
    METHOD_RUN_END, METHOD_RUN_RESUME, RunInfo, RunResumeParams, RunResumeResult, RunStatus,
};
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Pause {
    pub id: String,
    pub at: Option<DateTime<Utc>>,
    pub path: PathBuf,
    profile: String,
    lead: String,
    unconfined: bool,
}

pub(super) fn short(id: &str) -> String {
    let raw = id
        .strip_prefix("run-sess-")
        .or_else(|| id.strip_prefix("sess-"))
        .or_else(|| id.strip_prefix("apr-"))
        .unwrap_or(id);
    format!("#{}", raw.chars().take(8).collect::<String>())
}

impl Pause {
    pub fn from_info(info: &RunInfo) -> Self {
        let m = info.manifest.as_ref();
        Self {
            id: info.run_id.to_string(),
            at: m.map(|m| m.paused_at),
            path: info.workdir.clone(),
            lead: info.lead_session_id.to_string(),
            profile: m.map_or_else(|| "—".into(), |m| m.lead.profile.clone()),
            unconfined: info.lead_no_sandbox,
        }
    }
    pub fn project(&self) -> String {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
    pub fn label(&self) -> String {
        let when = self.at.map_or_else(
            || "sem checkpoint".into(),
            |at| {
                let elapsed = Utc::now().signed_duration_since(at).num_minutes().max(0);
                let age = match elapsed {
                    0 => "<1 min".to_string(),
                    1..60 => format!("{elapsed} min"),
                    60..1440 => format!("{}h {}min", elapsed / 60, elapsed % 60),
                    _ => format!("{}d {}h", elapsed / 1440, elapsed % 1440 / 60),
                };
                format!(
                    "{}   há {age:<10}",
                    at.with_timezone(&Local).format("%d/%m/%Y %H:%M")
                )
            },
        );
        format!("{when}   {}   {}", self.profile, short(&self.id))
    }
    pub fn row(&self) -> Row {
        Row::new(Target::Paused(self.clone()), self.label())
    }
    pub fn details(&self) -> Vec<String> {
        let mut lines = vec![
            self.path.display().to_string(),
            self.label(),
            format!("Run     {}", self.id),
            format!("Lead    {}", self.lead),
        ];
        if self.unconfined {
            lines.push("Atenção · lead sem sandbox do Octryx".into());
        }
        lines
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Resume,
    End,
}

pub(super) async fn apply(dir: &Path, p: &Pause, change: Change) -> Result<usize> {
    ensure!(actions::human(), "ação humana");
    let stamp = p.at.context("checkpoint ausente")?;
    let mut client = ControlClient::connect(dir).await?;
    let info = list_runs(&mut client)
        .await?
        .into_iter()
        .find(|r| r.run_id.as_str() == p.id)
        .context("run indisponível")?;
    ensure!(
        info.status == RunStatus::Paused && Pause::from_info(&info) == *p,
        "a pausa mudou"
    );
    match change {
        Change::End => {
            let result = client
                .call(
                    METHOD_RUN_END,
                    json!({"run_id":info.run_id,"expected_paused_at":stamp}),
                )
                .await?;
            ensure!(
                result["run_id"] == p.id && result["status"] == "ENDED",
                "encerramento não confirmado"
            );
            Ok(0)
        }
        Change::Resume => {
            let (cols, rows) = crate::term::size();
            let params = RunResumeParams {
                expected_paused_at: Some(stamp),
                run_id: info.run_id,
                lead_profile: None,
                lead_args: vec![],
                env: std::env::vars().collect(),
                cols,
                rows,
                no_sandbox: None,
            };
            let result: RunResumeResult = serde_json::from_value(
                client
                    .call(METHOD_RUN_RESUME, serde_json::to_value(params)?)
                    .await?,
            )?;
            ensure!(result.run_id.as_str() == p.id, "retomada não confirmada");
            Ok(result.divergences.len())
        }
    }
}

//! Autorização continua no daemon. O monitor descarta decisões desatualizadas.
use crate::ControlClient;
use anyhow::Result;
use anyhow::{Context, ensure};
use chrono::Utc;
use octryx_core::{
    SessionId,
    api::{
        ApprovalDecideParams, ApprovalListResult, ApprovalOutcome, ApprovalRequest,
        METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_SESSION_GET, RunStatus,
        SESSION_TOKEN_ENV, SessionInfo, SessionRef,
    },
};
use serde_json::json;
use std::path::Path;

pub fn human() -> bool {
    std::env::var_os(SESSION_TOKEN_ENV).is_none()
}

pub async fn lookup(client: &mut ControlClient, id: &str, sid: &str) -> Result<ApprovalRequest> {
    let list: ApprovalListResult =
        serde_json::from_value(client.call(METHOD_APPROVAL_LIST, json!({})).await?)?;
    list.pending
        .into_iter()
        .find(|a| a.approval_id == id && a.session_id.as_str() == sid)
        .context("pedido indisponível")
}

pub fn late(a: &ApprovalRequest) -> bool {
    a.waiting_decision || a.expires_at <= Utc::now()
}

pub fn can_approve(a: &ApprovalRequest) -> bool {
    !a.command_truncated && !a.command.trim().is_empty()
}

pub async fn decide(
    dir: &Path,
    shown: &ApprovalRequest,
    was_late: bool,
    approve: bool,
) -> Result<()> {
    ensure!(human(), "ação humana");
    ensure!(!approve || can_approve(shown), "comando incompleto");
    let mut client = ControlClient::connect(dir).await?;
    let params = SessionRef {
        session_id: shown.session_id.clone(),
    };
    let info: SessionInfo = serde_json::from_value(
        client
            .call(METHOD_SESSION_GET, serde_json::to_value(params)?)
            .await?,
    )?;
    ensure!(
        info.session_id == shown.session_id && !info.state.is_exited() && info.ended_at.is_none(),
        "sessão encerrada"
    );
    let current = lookup(&mut client, &shown.approval_id, shown.session_id.as_str()).await?;
    ensure!(
        &current == shown && late(&current) == was_late,
        "pedido alterado"
    );
    let params = ApprovalDecideParams {
        expected_late: Some(was_late),
        approval_id: shown.approval_id.clone(),
        approve,
        note: None,
    };
    let outcome: ApprovalOutcome = serde_json::from_value(
        client
            .call(METHOD_APPROVAL_DECIDE, serde_json::to_value(params)?)
            .await?,
    )?;
    ensure!(
        outcome.approval_id == shown.approval_id && outcome.approved == approve,
        "resposta divergente"
    );
    Ok(())
}

pub async fn validate_attach(dir: &Path, run: &str, sid: &str) -> Result<SessionId> {
    ensure!(human(), "ação humana");
    let id = SessionId::new(sid.to_owned())?;
    let mut client = ControlClient::connect(dir).await?;
    ensure!(
        crate::list_runs(&mut client)
            .await?
            .iter()
            .any(|r| r.run_id.as_str() == run
                && r.status == RunStatus::Active
                && r.sessions.contains(&id)),
        "sessão indisponível"
    );
    Ok(id)
}

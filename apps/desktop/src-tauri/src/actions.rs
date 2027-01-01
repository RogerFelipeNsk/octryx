use super::*;
use chrono::{DateTime, Utc};
use octryx_client::actions;
use octryx_core::api::{ApprovalRequest, METHOD_RUN_END, METHOD_RUN_RESUME, RunResumeResult};
use serde::Deserialize;
use serde_json::json;

pub(super) fn operator<R: tauri::Runtime>(window: &tauri::Window<R>) -> Result<PathBuf, Failure> {
    if window.label() != "main"
        || !actions::human()
        || std::env::var_os("OCTRYX_SESSION_ID").is_some()
    {
        return Err(Failure::Forbidden);
    }
    resolve_data_dir(std::env::var_os("OCTRYX_DATA_DIR").map(PathBuf::from))
        .map_err(|_| Failure::Directory)
}

#[tauri::command]
pub(super) async fn decide<R: tauri::Runtime>(
    window: tauri::Window<R>,
    request: ApprovalRequest,
    late: bool,
    approve: bool,
) -> Result<(), Failure> {
    let dir = operator(&window)?;
    timeout(LIMIT, actions::decide(&dir, &request, late, approve))
        .await
        .map_err(|_| Failure::Timeout)?
        .map_err(|_| Failure::Changed)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Change {
    Resume,
    End,
}

#[derive(Deserialize)]
pub(super) struct Pause {
    id: String,
    path: PathBuf,
    paused_at: DateTime<Utc>,
    profile: String,
    unconfined: bool,
}

async fn apply(dir: &Path, review: &Pause, action: Change) -> Result<usize, Failure> {
    let mut client = connect(dir).await?;
    let run = list_runs(&mut client)
        .await
        .map_err(|_| Failure::Protocol)?
        .into_iter()
        .find(|r| r.run_id.as_str() == review.id)
        .ok_or(Failure::Changed)?;
    let manifest = run.manifest.ok_or(Failure::Changed)?;
    if run.status != RunStatus::Paused
        || run.workdir != review.path
        || manifest.paused_at != review.paused_at
        || manifest.lead.profile != review.profile
        || run.lead_no_sandbox != review.unconfined
    {
        return Err(Failure::Changed);
    }
    let mut params = json!({"run_id":review.id,"expected_paused_at":review.paused_at});
    match action {
        Change::End => {
            let result = client
                .call(METHOD_RUN_END, params)
                .await
                .map_err(|_| Failure::Changed)?;
            if result["run_id"] != review.id || result["status"] != "ENDED" {
                return Err(Failure::Protocol);
            }
            Ok(0)
        }
        Change::Resume => {
            params["cols"] = json!(120);
            params["rows"] = json!(36);
            // O daemon filtra o ambiente de acordo com a lista do perfil.
            params["env"] = json!(
                std::env::vars_os()
                    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                    .collect::<std::collections::BTreeMap<_, _>>()
            );
            let result: RunResumeResult = serde_json::from_value(
                client
                    .call(METHOD_RUN_RESUME, params)
                    .await
                    .map_err(|_| Failure::Changed)?,
            )
            .map_err(|_| Failure::Protocol)?;
            if result.run_id.as_str() != review.id {
                return Err(Failure::Protocol);
            }
            Ok(result.divergences.len())
        }
    }
}

#[tauri::command]
pub(super) async fn change_pause<R: tauri::Runtime>(
    window: tauri::Window<R>,
    review: Pause,
    action: Change,
) -> Result<usize, Failure> {
    let dir = operator(&window)?;
    timeout(Duration::from_secs(120), apply(&dir, &review, action))
        .await
        .map_err(|_| Failure::Timeout)?
}

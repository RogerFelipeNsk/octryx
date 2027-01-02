#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;

use octryx_client::{ControlClient, list_runs, resolve_data_dir};
use octryx_core::api::RunStatus;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{sleep, timeout},
};

const LIMIT: Duration = Duration::from_secs(5);

mod actions;
mod board;
mod evidence;
mod intake;
mod native;
mod settings;
mod storage;
use board::{Board, snapshot};

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Directory,
    Offline,
    Protocol,
    Configuration,
    Changed,
    Forbidden,
    Timeout,
}

async fn connect(dir: &Path) -> Result<ControlClient, Failure> {
    octryx_client::validate_socket_path(&dir.join("octryxd.sock"))
        .map_err(|_| Failure::Directory)?;
    ControlClient::connect(dir)
        .await
        .map_err(|_| Failure::Offline)
}

// Uma única assinatura por janela. Eventos invalidam a projeção, sem expor payloads à WebView.
async fn observe(dir: &Path, send: impl Fn(Board) -> bool) -> Result<(), Failure> {
    let mut stream = timeout(LIMIT, async {
        let mut client = connect(dir).await?;
        client
            .start_events(">", None)
            .await
            .map_err(|_| Failure::Protocol)?;
        Ok::<_, Failure>(client)
    })
    .await
    .map_err(|_| Failure::Timeout)??;
    let dirty = Notify::new();
    let events = stream.read_events(|event| {
        let subject = event.subject.as_str();
        if ["runs.", "agents.", "tasks.", "approvals.", "approval."]
            .iter()
            .any(|p| subject.starts_with(p))
        {
            dirty.notify_one();
        }
        Ok(())
    });
    // Refazer a leitura completa em vez de aplicar deltas potencialmente duplicados.
    let snapshots = async {
        loop {
            let rows = timeout(LIMIT, snapshot(dir))
                .await
                .map_err(|_| Failure::Timeout)??;
            if !send(rows) {
                return Ok(());
            }
            // Reconciliar eventos ausentes e atualizar a idade dos sinais.
            let _ = timeout(Duration::from_secs(30), dirty.notified()).await;
            sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        result = events => Err(if result.is_ok() { Failure::Offline } else { Failure::Protocol }),
        result = snapshots => result,
    }
}

#[tauri::command]
async fn watch<R: tauri::Runtime>(
    updates: tauri::ipc::Channel<Board>,
    notifications: Option<bool>,
    notices: tauri::State<'_, native::Notices>,
    window: tauri::Window<R>,
    previous: tauri::State<'_, std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
) -> Result<(), Failure> {
    if window.label() != "main" {
        return Err(Failure::Protocol);
    }
    let dir = resolve_data_dir(std::env::var_os("OCTRYX_DATA_DIR").map(PathBuf::from))
        .map_err(|_| Failure::Directory)?;
    let (cancel, replaced) = tokio::sync::oneshot::channel();
    previous
        .lock()
        .map_err(|_| Failure::Protocol)?
        .replace(cancel);
    tokio::select! {
        _ = replaced => Ok(()),
        result = observe(&dir, |rows| {notices.observe(&window,&rows,notifications.unwrap_or(false));updates.send(rows).is_ok()}) => result
    }
}

fn application<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .manage(native::Notices::default())
        .manage(std::sync::Mutex::new(
            None::<tokio::sync::oneshot::Sender<()>>,
        ))
        .invoke_handler(tauri::generate_handler![
            watch,
            native::autostart,
            intake::board_action,
            intake::board_handoff,
            intake::delivery,
            evidence::evidence,
            evidence::activity,
            evidence::attach_command,
            intake::prerequisites,
            intake::board_projects,
            actions::decide,
            settings::settings,
            storage::storage_summary,
            actions::change_pause
        ])
}

fn main() {
    application(
        tauri::Builder::default()
            .plugin(tauri_plugin_autostart::Builder::new().build())
            .plugin(tauri_plugin_notification::init())
            .setup(native::install),
    )
    .run(tauri::generate_context!())
    .expect("falha ao iniciar o Octryx Desktop");
}

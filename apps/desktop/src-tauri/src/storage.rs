//! Consulta somente leitura do uso de disco e limpeza simulada via `clean.list`.
use super::*;
use octryx_core::api::{CleanListResult, METHOD_CLEAN_LIST};
use serde_json::json;

const STORAGE_LIMIT: Duration = Duration::from_secs(120);

fn require_main_window_label(label: &str) -> Result<(), Failure> {
    if label != "main" {
        return Err(Failure::Forbidden);
    }
    Ok(())
}

async fn fetch(dir: &Path) -> Result<CleanListResult, Failure> {
    let mut client = connect(dir).await?;
    let raw = client
        .call(METHOD_CLEAN_LIST, json!({}))
        .await
        .map_err(|_| Failure::Protocol)?;
    serde_json::from_value(raw).map_err(|_| Failure::Protocol)
}

#[tauri::command]
pub(super) async fn storage_summary<R: tauri::Runtime>(
    window: tauri::Window<R>,
) -> Result<CleanListResult, Failure> {
    require_main_window_label(window.label())?;
    let dir = actions::operator(&window)?;
    timeout(STORAGE_LIMIT, fetch(&dir))
        .await
        .map_err(|_| Failure::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::api::{CleanWorktreeEntry, DiskUsageCategory};
    use serde_json::Value;
    use std::fs;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };

    #[tokio::test]
    async fn fetch_reads_clean_list_without_modifying_files() {
        let dir = tempfile::tempdir().unwrap();
        let sentinel = dir.path().join("manter.txt");
        fs::write(&sentinel, "intacto").unwrap();

        let server = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
        let expected = CleanListResult {
            worktrees_dir: dir.path().join("worktrees"),
            total_bytes: 3072,
            removable_bytes: 1024,
            entries: vec![
                CleanWorktreeEntry {
                    name: "wt-ok".into(),
                    path: dir.path().join("worktrees/wt-ok"),
                    size_bytes: 1024,
                    repo: Some(PathBuf::from("/repo")),
                    branch: Some("octryx/wt-ok".into()),
                    session_id: None,
                    session_active: false,
                    run_id: None,
                    run_status: Some(RunStatus::Ended),
                    task_id: None,
                    task_status: None,
                    git_registered: true,
                    removable: true,
                    reasons: Vec::new(),
                },
                CleanWorktreeEntry {
                    name: "wt-dirty".into(),
                    path: dir.path().join("worktrees/wt-dirty"),
                    size_bytes: 2048,
                    repo: Some(PathBuf::from("/repo")),
                    branch: Some("octryx/wt-dirty".into()),
                    session_id: None,
                    session_active: false,
                    run_id: None,
                    run_status: Some(RunStatus::Active),
                    task_id: None,
                    task_status: None,
                    git_registered: true,
                    removable: false,
                    reasons: vec!["alteração local não commitada".into()],
                },
            ],
            warnings: vec!["aviso de teste".into()],
            data_dir_total_bytes: 8192,
            categories: vec![
                DiskUsageCategory {
                    category: "worktrees".into(),
                    bytes: 3072,
                    items: 2,
                    removable_bytes: 1024,
                },
                DiskUsageCategory {
                    category: "database".into(),
                    bytes: 5120,
                    items: 1,
                    removable_bytes: 0,
                },
            ],
        };
        let payload = serde_json::to_value(&expected).unwrap();

        let daemon = async {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(&mut socket)
                .read_line(&mut line)
                .await
                .unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["method"], METHOD_CLEAN_LIST);
            assert_ne!(req["method"], "clean.apply");
            let response = json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "result": payload,
            });
            socket
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        };

        let (result, ()) = tokio::join!(fetch(dir.path()), daemon);
        assert_eq!(result.unwrap(), expected);
        assert_eq!(fs::read_to_string(&sentinel).unwrap(), "intacto");
    }

    #[tokio::test]
    async fn fetch_handles_offline_and_invalid_payload() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(fetch(dir.path()).await, Err(Failure::Offline));

        let server = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
        let daemon = async {
            let (mut socket, _) = server.accept().await.unwrap();
            let mut line = String::new();
            BufReader::new(&mut socket)
                .read_line(&mut line)
                .await
                .unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["method"], METHOD_CLEAN_LIST);
            let response = json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "result": { "unexpected": true },
            });
            socket
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        };
        let (result, ()) = tokio::join!(fetch(dir.path()), daemon);
        assert_eq!(result, Err(Failure::Protocol));
    }

    #[test]
    fn require_main_window_label_accepts_only_main() {
        assert_eq!(require_main_window_label("main"), Ok(()));
        assert_eq!(require_main_window_label("other"), Err(Failure::Forbidden));
        assert_eq!(require_main_window_label(""), Err(Failure::Forbidden));
        assert_eq!(require_main_window_label("main2"), Err(Failure::Forbidden));
    }

    #[test]
    fn storage_summary_rejects_non_main_window() {
        use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
        let app = application(mock_builder())
            .build(mock_context(noop_assets()))
            .unwrap();
        let view = tauri::WebviewWindowBuilder::new(&app, "other", Default::default())
            .build()
            .unwrap();
        let result = get_ipc_response(
            &view,
            tauri::webview::InvokeRequest {
                cmd: "storage_summary".into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::default(),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        );
        assert_eq!(result.unwrap_err(), json!("forbidden"));
    }
}

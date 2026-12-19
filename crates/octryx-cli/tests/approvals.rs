//! TASK-B1: `octryx approvals` / `approve` / `deny` contra um daemon falso.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use octryx_core::api::{METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

struct FakeDaemon {
    dir: TempDir,
    received: Arc<Mutex<Vec<(String, Value)>>>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl FakeDaemon {
    fn start(handler: impl Fn(&str, &Value) -> Value + Send + Sync + 'static) -> Self {
        let dir = TempDir::new().unwrap();
        let sock = dir.path().join("octryxd.sock");
        let received = Arc::new(Mutex::new(Vec::new()));
        let received_bg = Arc::clone(&received);
        let handler = Arc::new(handler);
        let handle = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::bind(&sock).unwrap();
                let Ok(Ok((stream, _))) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
                else {
                    return;
                };
                let (reader, mut writer) = stream.into_split();
                let mut reader = BufReader::new(reader);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                let params = req.get("params").cloned().unwrap_or(Value::Null);
                received_bg
                    .lock()
                    .unwrap()
                    .push((method.clone(), params.clone()));
                let result = handler(&method, &params);
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": result,
                });
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                let _ = writer.write_all(out.as_bytes()).await;
                let _ = writer.flush().await;
            });
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let sock_path = dir.path().join("octryxd.sock");
        while !sock_path.exists() {
            assert!(
                Instant::now() < deadline,
                "servidor falso não criou o socket"
            );
            thread::sleep(Duration::from_millis(5));
        }
        Self {
            dir,
            received,
            handle: Some(handle),
        }
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    fn last_request(&self) -> (String, Value) {
        self.received.lock().unwrap().last().cloned().unwrap()
    }
}

fn sample_approval() -> Value {
    json!({
        "approval_id": "appr-1",
        "session_id": "sess-w1",
        "role": "worker",
        "task_id": "TASK-1",
        "tool": "Bash",
        "summary": "git checkout main",
        "rule": "ask-checkout",
        "requested_at": "2026-11-20T20:00:00Z",
        "expires_at": "2026-11-20T20:02:00Z"
    })
}

fn run_octryx(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .output()
        .expect("executar octryx")
}

#[test]
fn approvals_lists_pending_via_approval_list() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, METHOD_APPROVAL_LIST);
        json!({ "pending": [sample_approval()] })
    });
    let out = run_octryx(daemon.data_dir(), &["approvals"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("appr-1"), "{stdout}");
    assert!(stdout.contains("git checkout main"), "{stdout}");
    let (method, _) = daemon.last_request();
    assert_eq!(method, METHOD_APPROVAL_LIST);
}

#[test]
fn approve_and_deny_call_approval_decide() {
    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, METHOD_APPROVAL_DECIDE);
        assert_eq!(params["approval_id"], "appr-1");
        assert_eq!(params["approve"], true);
        assert_eq!(params["note"], "ok");
        json!({ "ok": true })
    });
    let out = run_octryx(daemon.data_dir(), &["approve", "appr-1", "--note", "ok"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("aprovado"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    drop(daemon);

    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, METHOD_APPROVAL_DECIDE);
        assert_eq!(params["approval_id"], "appr-2");
        assert_eq!(params["approve"], false);
        assert!(params.get("note").is_none() || params["note"].is_null());
        json!({ "ok": true })
    });
    let out = run_octryx(daemon.data_dir(), &["deny", "appr-2"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("negado"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let (method, params) = daemon.last_request();
    assert_eq!(method, METHOD_APPROVAL_DECIDE);
    assert_eq!(params["approve"], false);
}

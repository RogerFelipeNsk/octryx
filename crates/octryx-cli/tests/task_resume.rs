use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

struct TestDaemon {
    dir: TempDir,
    handle: Option<JoinHandle<()>>,
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
    }
}

impl TestDaemon {
    fn start(escalated_task_id: Option<&str>) -> Self {
        let dir = TempDir::new().unwrap();
        let socket = dir.path().join("octryxd.sock");
        let server_socket = socket.clone();
        let escalated_task_id = escalated_task_id.map(str::to_owned);
        let handle = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = UnixListener::bind(server_socket).unwrap();
                let (stream, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                    .await
                    .expect("CLI did not connect to test daemon")
                    .unwrap();
                let (reader, mut writer) = stream.into_split();
                let mut reader = BufReader::new(reader);
                let mut request = String::new();
                tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut request))
                    .await
                    .expect("CLI request timed out")
                    .unwrap();
                let request: Value = serde_json::from_str(&request).unwrap();
                assert_eq!(request["method"], "task.resume");
                let response = if request["params"]["task_id"].as_str()
                    == escalated_task_id.as_deref()
                    && escalated_task_id.is_some()
                {
                    assert_eq!(request["params"]["reason"], "operator reason");
                    json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "result": {"revision": 8, "seq": 42},
                    })
                } else {
                    json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "error": {"code": -32004, "message": "task not found"},
                    })
                };
                writer
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .unwrap();
            });
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "test daemon socket not created");
            thread::sleep(Duration::from_millis(5));
        }
        Self {
            dir,
            handle: Some(handle),
        }
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }
}

async fn run_cli(data_dir: &Path, task_id: &str, reason: &str) -> std::process::Output {
    let mut command = tokio::process::Command::new(octryx_bin());
    command
        .arg("--data-dir")
        .arg(data_dir)
        .args(["task", "resume", task_id, "--reason", reason, "--json"])
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .expect("octryx CLI timed out")
        .expect("failed to run octryx CLI")
}

#[tokio::test]
async fn cli_task_resume_json_reports_revision_and_seq() {
    // The fake daemon fixture models this task in ESCALATED state.
    let daemon = TestDaemon::start(Some("T-RESUME-CLI"));
    let output = run_cli(daemon.data_dir(), "T-RESUME-CLI", "operator reason").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["revision"], 8);
    assert_eq!(result["seq"], 42);
}

#[tokio::test]
async fn cli_task_resume_missing_task_exits_with_error() {
    let daemon = TestDaemon::start(None);
    let output = run_cli(daemon.data_dir(), "T-RESUME-MISSING", "operator reason").await;
    assert!(!output.status.success());
}

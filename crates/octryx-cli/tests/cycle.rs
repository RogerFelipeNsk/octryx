//! TASK-B2: `octryx signal`, `stop --all` e `task show` contra um daemon falso.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use octryx_core::api::{METHOD_SYSTEM_STOP_ALL, METHOD_TASK_SIGNAL};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::watch;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

type RpcHandler = Arc<dyn Fn(&str, &Value) -> Value + Send + Sync>;

struct FakeDaemon {
    dir: TempDir,
    received: Arc<Mutex<Vec<(String, Value)>>>,
    handle: Option<JoinHandle<()>>,
    stop: Option<watch::Sender<bool>>,
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        let sock = self.dir.path().join("octryxd.sock");
        let _ = std::os::unix::net::UnixStream::connect(&sock);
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
        let handler: RpcHandler = Arc::new(handler);
        let (stop, stop_rx) = watch::channel(false);
        let handle = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::bind(&sock).unwrap();
                loop {
                    let mut stop_rx = stop_rx.clone();
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break };
                            if *stop_rx.borrow() {
                                break;
                            }
                            let received_bg = Arc::clone(&received_bg);
                            let handler = Arc::clone(&handler);
                            tokio::spawn(async move {
                                handle_conn(stream, received_bg, handler).await;
                            });
                        }
                    }
                }
            });
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let sock_path = dir.path().join("octryxd.sock");
        while !sock_path.exists() {
            assert!(Instant::now() < deadline, "socket falso ausente");
            thread::sleep(Duration::from_millis(5));
        }
        Self {
            dir,
            received,
            handle: Some(handle),
            stop: Some(stop),
        }
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.received.lock().unwrap().clone()
    }
}

async fn handle_conn(
    stream: tokio::net::UnixStream,
    received: Arc<Mutex<Vec<(String, Value)>>>,
    handler: RpcHandler,
) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => return,
        };
        let method = req["method"].as_str().unwrap_or("").to_string();
        let params = req.get("params").cloned().unwrap_or(Value::Null);
        received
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
        if writer.write_all(out.as_bytes()).await.is_err() {
            return;
        }
        let _ = writer.flush().await;
    }
}

fn run_octryx(data_dir: &Path, args: &[&str]) -> Output {
    run_octryx_with(data_dir, args, &[], None, None)
}

fn run_octryx_with(
    data_dir: &Path,
    args: &[&str],
    envs: &[(&str, Option<&str>)],
    stdin: Option<&str>,
    cwd: Option<&Path>,
) -> Output {
    let mut cmd = Command::new(octryx_bin());
    cmd.arg("--data-dir").arg(data_dir).args(args);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    for (key, value) in envs {
        match value {
            Some(v) => {
                cmd.env(key, v);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn octryx");
    if let Some(body) = stdin {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        drop(child.stdin.take());
    }
    child.wait_with_output().expect("wait octryx")
}

const SAMPLE_EVENT_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn sample_task_state() -> Value {
    json!({
        "task_id": "TASK-B2",
        "run_id": null,
        "status": "CHANGES_REQUESTED",
        "round": 1,
        "rounds_total": 2,
        "assignee": "worker-1",
        "revision": 4,
        "created_at": "2026-11-20T12:00:00Z",
        "updated_at": "2026-11-20T12:05:00Z",
        "last_diff_hash": null,
        "last_failure_sig": null,
        "contract": null
    })
}

fn sample_events() -> Value {
    json!([
        {
            "id": SAMPLE_EVENT_ID,
            "subject": "tasks.TASK-B2.checks.failed",
            "type": "checks.failed",
            "run_id": null,
            "task_id": "TASK-B2",
            "source": "core",
            "round": 1,
            "correlation_id": null,
            "causation_id": null,
            "depth": 0,
            "ts": "2026-11-20T12:04:00Z",
            "payload": {
                "round": 1,
                "commit": "abc123def",
                "results": [{
                    "command": "cargo test",
                    "ok": false,
                    "exit_code": 1,
                    "duration_ms": 120,
                    "output_tail": "1 failed",
                    "timed_out": false
                }],
                "scope_violations": [],
                "sensitive_findings": [],
                "diff_hash": "deadbeef",
                "failure_signature": "cargo-test-1"
            }
        },
        {
            "id": SAMPLE_EVENT_ID,
            "subject": "tasks.TASK-B2.changes_requested",
            "type": "changes_requested",
            "run_id": null,
            "task_id": "TASK-B2",
            "source": "core",
            "round": 1,
            "correlation_id": null,
            "causation_id": null,
            "depth": 0,
            "ts": "2026-11-20T12:05:00Z",
            "payload": {
                "round": 1,
                "verdict": {
                    "verdict": "changes_requested",
                    "summary": "Falta teste do parser",
                    "items": [{
                        "file": "src/lib.rs",
                        "issue": "parser nao cobre NDJSON",
                        "severity": "high",
                        "acceptance_ref": 1,
                        "suggestion": "adicione fixture"
                    }]
                },
                "reviewer_profile": "claude",
                "attempts": 1
            }
        }
    ])
}

#[test]
fn signal_without_daemon_exits_zero_quickly() {
    let dir = TempDir::new().unwrap();
    let started = Instant::now();
    let out = run_octryx_with(
        dir.path(),
        &["signal", "submitted", "--commit", "abc123"],
        &[("OCTRYX_SESSION_TOKEN", Some("tok-1"))],
        None,
        None,
    );
    let elapsed = started.elapsed();
    assert!(
        out.status.success(),
        "esperado exit 0, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "signal sem daemon demorou {elapsed:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.is_empty(), "erro deveria ir para stderr");
}

#[test]
fn signal_submitted_sends_task_signal() {
    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, METHOD_TASK_SIGNAL);
        assert_eq!(params["token"], "tok-1");
        assert_eq!(params["signal"]["kind"], "submitted");
        assert_eq!(params["signal"]["commit"], "abc123def");
        assert_eq!(params["signal"]["summary"], "pronto");
        json!({
            "task_id": "TASK-B2",
            "status": "SUBMITTED",
            "round": 1
        })
    });
    let out = run_octryx_with(
        daemon.data_dir(),
        &[
            "signal",
            "submitted",
            "--commit",
            "abc123def",
            "--note",
            "pronto",
        ],
        &[("OCTRYX_SESSION_TOKEN", Some("tok-1"))],
        None,
        None,
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("TASK-B2"), "{stdout}");
    assert!(stdout.contains("SUBMITTED"), "{stdout}");
    let calls = daemon.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, METHOD_TASK_SIGNAL);
}

#[test]
fn stop_all_stops_sessions_and_then_terminates_the_daemon_process() {
    use std::os::unix::process::ExitStatusExt;

    // Processo descartável no papel do daemon, para conferir o sinal recebido.
    let mut victim = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = victim.id();
    let daemon = FakeDaemon::start(move |method, params| match method {
        METHOD_SYSTEM_STOP_ALL => {
            assert!(params.is_null() || params.as_object().is_some_and(serde_json::Map::is_empty));
            json!({ "stopped_sessions": ["s1", "s2", "s3"], "blocked_tasks": [] })
        }
        "system.ping" => {
            json!({ "version": "0.1.0", "pid": pid, "uptime_ms": 1, "data_dir": "/tmp/example" })
        }
        other => panic!("método inesperado: {other}"),
    });
    let out = run_octryx(daemon.data_dir(), &["stop", "--all"]);
    let still_running = victim.try_wait().unwrap().is_none();
    if still_running && !out.status.success() {
        let _ = victim.kill();
    }
    let status = victim.wait().unwrap();
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(status.signal(), Some(15));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("3 sessão"), "{stdout}");
    let methods: Vec<String> = daemon.calls().into_iter().map(|call| call.0).collect();
    assert_eq!(methods, [METHOD_SYSTEM_STOP_ALL, "system.ping"]);
}

#[test]
fn task_show_formats_checks_and_verdict_from_events() {
    let daemon = FakeDaemon::start(|method, params| match method {
        "task.get" => {
            assert_eq!(params["task_id"], "TASK-B2");
            sample_task_state()
        }
        "events.list" => {
            let filter = params["filter"].as_str().unwrap_or_default();
            assert!(filter.contains("TASK-B2"), "filtro inesperado: {filter}");
            sample_events()
        }
        other => panic!("método inesperado {other}"),
    });
    let out = run_octryx(daemon.data_dir(), &["task", "show", "TASK-B2"]);
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("task: TASK-B2"), "{stdout}");
    assert!(stdout.contains("status: CHANGES_REQUESTED"), "{stdout}");
    assert!(stdout.contains("rodada: 1 (total: 2)"), "{stdout}");
    assert!(stdout.contains("último check (checks.failed)"), "{stdout}");
    assert!(stdout.contains("commit: abc123def"), "{stdout}");
    assert!(stdout.contains("[falhou] cargo test"), "{stdout}");
    assert!(
        stdout.contains("último veredito (changes_requested)"),
        "{stdout}"
    );
    assert!(stdout.contains("revisor: claude"), "{stdout}");
    assert!(stdout.contains("Falta teste do parser"), "{stdout}");
}

#[test]
fn signal_progress_and_blocked_map_note() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, METHOD_TASK_SIGNAL);
        json!({
            "task_id": "TASK-B2",
            "status": "IN_PROGRESS",
            "round": 1
        })
    });
    let progress = run_octryx_with(
        daemon.data_dir(),
        &["signal", "progress", "--note", "ainda rodando"],
        &[("OCTRYX_SESSION_TOKEN", Some("tok-1"))],
        None,
        None,
    );
    assert!(
        progress.status.success(),
        "{}",
        String::from_utf8_lossy(&progress.stderr)
    );
    drop(daemon);

    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, METHOD_TASK_SIGNAL);
        assert_eq!(params["signal"]["kind"], "blocked");
        assert_eq!(params["signal"]["reason"], "sem contexto");
        json!({
            "task_id": "TASK-B2",
            "status": "BLOCKED",
            "round": 1
        })
    });
    let blocked = run_octryx_with(
        daemon.data_dir(),
        &["signal", "blocked", "--note", "sem contexto"],
        &[("OCTRYX_SESSION_TOKEN", Some("tok-1"))],
        None,
        None,
    );
    assert!(
        blocked.status.success(),
        "{}",
        String::from_utf8_lossy(&blocked.stderr)
    );
    let calls = daemon.calls();
    assert_eq!(calls[0].1["signal"]["kind"], "blocked");
    assert_eq!(calls[0].1["signal"]["reason"], "sem contexto");
}

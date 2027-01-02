//! TASK-B2: `octryx runs/pause/end` e `octryx <perfil> --resume` contra um daemon falso.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use octryx_core::api::{
    AttachFrame, METHOD_RUN_END, METHOD_RUN_LIST, METHOD_RUN_PAUSE, METHOD_RUN_RESUME,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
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
        // Fim do PTY: a sessão acabou e o daemon fecha a conexão.
        if result["test_hangup"] == true {
            let mut seen = Vec::new();
            loop {
                match AttachFrame::decode(&seen) {
                    Ok(Some((AttachFrame::Focus, _))) | Err(_) => return,
                    Ok(Some((_, used))) => {
                        seen.drain(..used);
                    }
                    Ok(None) => {
                        if reader.read_buf(&mut seen).await.unwrap_or(0) == 0 {
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn wait_output(child: Child, timeout: Duration) -> Output {
    let pid = child.id();
    let handle = thread::spawn(move || child.wait_with_output());
    let start = Instant::now();
    while start.elapsed() < timeout {
        if handle.is_finished() {
            return handle.join().expect("join octryx").expect("wait octryx");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    panic!("octryx não terminou em {:?}", timeout);
}

fn run_octryx(data_dir: &Path, args: &[&str]) -> Output {
    run_octryx_in(data_dir, args, None)
}

fn run_octryx_in(data_dir: &Path, args: &[&str], cwd: Option<&Path>) -> Output {
    let mut cmd = Command::new(octryx_bin());
    cmd.arg("--data-dir").arg(data_dir).args(args);
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = cmd.spawn().expect("spawn octryx");
    wait_output(child, Duration::from_secs(10))
}

fn sample_session(id: &str) -> Value {
    json!({
        "session_id": id,
        "profile": "claude",
        "adapter": "claude-code",
        "role": "lead",
        "state": {"state": "idle"},
        "pid": 7,
        "workdir": "/tmp/work",
        "task_id": null,
        "native_session_id": null,
        "started_at": "2026-11-20T15:00:00Z",
        "ended_at": null,
        "end_reason": null,
        "attached_clients": 1
    })
}

fn run_json(id: &str, status: &str, workdir: &Path, paused_at: Option<&str>) -> Value {
    let manifest = paused_at.map(|ts| {
        json!({
            "run_id": id,
            "paused_at": ts,
            "reason": "user_pause",
            "clean": true,
            "lead": {
                "session_id": "sess-lead",
                "profile": "claude",
                "role": "lead",
                "task_id": null,
                "round": null,
                "workdir": workdir,
                "checkpoint_ref": null,
                "native_session_id": null,
                "handoff": null,
                "last_state": {"state": "idle"}
            },
            "sessions": [],
            "pending_inbox": {},
            "elapsed_minutes": {}
        })
    });
    json!({
        "run_id": id,
        "status": status,
        "lead_session_id": "sess-lead",
        "workdir": workdir,
        "sessions": ["sess-lead"],
        "manifest": manifest
    })
}

fn resume_result(run_id: &str) -> Value {
    json!({
        "run_id": run_id,
        "lead_session_id": "sess-lead-new",
        "sessions": ["sess-lead-new"],
        "divergences": []
    })
}

#[test]
fn runs_pause_and_end_call_the_right_methods() {
    let daemon = FakeDaemon::start(|method, _params| match method {
        METHOD_RUN_LIST => json!([
            run_json("run-live", "ACTIVE", Path::new("/tmp/work"), None),
            run_json(
                "run-old",
                "ENDED",
                Path::new("/tmp/work"),
                Some("2026-11-20T12:00:00Z")
            ),
        ]),
        METHOD_RUN_PAUSE | METHOD_RUN_END => json!({}),
        _ => json!({}),
    });

    let listed = run_octryx(daemon.data_dir(), &["runs"]);
    assert!(
        listed.status.success(),
        "runs: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.contains("run-live"), "{stdout}");
    assert!(!stdout.contains("run-old"), "{stdout}");

    let listed_all = run_octryx(daemon.data_dir(), &["runs", "--all"]);
    assert!(listed_all.status.success());
    let all_out = String::from_utf8_lossy(&listed_all.stdout);
    assert!(all_out.contains("run-old"), "{all_out}");

    let paused = run_octryx(daemon.data_dir(), &["pause", "run-live"]);
    assert!(
        paused.status.success(),
        "pause: {}",
        String::from_utf8_lossy(&paused.stderr)
    );

    let ended = run_octryx(daemon.data_dir(), &["end", "run-live"]);
    assert!(
        ended.status.success(),
        "end: {}",
        String::from_utf8_lossy(&ended.stderr)
    );

    let methods: Vec<String> = daemon.calls().iter().map(|(m, _)| m.clone()).collect();
    assert!(
        methods.contains(&METHOD_RUN_LIST.to_string()),
        "{methods:?}"
    );
    let pause = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == METHOD_RUN_PAUSE)
        .expect("run.pause");
    assert_eq!(pause.1["run_id"], "run-live");
    assert_eq!(pause.1["reason"], "user_pause");
    let end = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == METHOD_RUN_END)
        .expect("run.end");
    assert_eq!(end.1["run_id"], "run-live");
}

#[test]
fn resume_without_id_picks_the_most_recent_paused_run() {
    let cwd = TempDir::new().unwrap();
    let workdir = cwd.path().canonicalize().unwrap();
    let older = run_json("run-old", "PAUSED", &workdir, Some("2026-11-20T12:00:00Z"));
    let newer = run_json("run-new", "PAUSED", &workdir, Some("2026-11-20T15:00:00Z"));
    let daemon = FakeDaemon::start(move |method, params| match method {
        METHOD_RUN_LIST => json!([older.clone(), newer.clone()]),
        "run.get" => json!({"status":"PAUSED"}),
        METHOD_RUN_RESUME => resume_result(params["run_id"].as_str().unwrap_or("")),
        "session.attach" => sample_session("sess-lead-new"),
        "session.list" => json!([sample_session("sess-lead-new")]),
        _ => json!({}),
    });

    let out = run_octryx_in(daemon.data_dir(), &["claude", "--resume"], Some(cwd.path()));
    assert!(
        out.status.success(),
        "resume: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let resume = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == METHOD_RUN_RESUME)
        .expect("run.resume");
    assert_eq!(resume.1["run_id"], "run-new");
    assert_eq!(resume.1["lead_profile"], "claude");
}

#[test]
fn resume_without_id_refuses_ambiguous_paused_runs() {
    let cwd = TempDir::new().unwrap();
    let workdir = cwd.path().canonicalize().unwrap();
    let a = run_json("run-a", "PAUSED", &workdir, Some("2026-11-20T15:00:00Z"));
    let b = run_json("run-b", "PAUSED", &workdir, Some("2026-11-20T15:00:00Z"));
    let daemon = FakeDaemon::start(move |method, _params| match method {
        METHOD_RUN_LIST => json!([a.clone(), b.clone()]),
        METHOD_RUN_RESUME => panic!("não deveria retomar quando ambíguo"),
        _ => json!({}),
    });

    let out = run_octryx_in(daemon.data_dir(), &["claude", "--resume"], Some(cwd.path()));
    assert!(
        !out.status.success(),
        "ambíguo deveria falhar: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let err = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(err.contains("informe o id"), "{err}");
    assert!(err.contains("run-a"), "{err}");
    assert!(err.contains("run-b"), "{err}");
    assert!(
        !daemon.calls().iter().any(|(m, _)| m == METHOD_RUN_RESUME),
        "run.resume não deveria ter sido chamado: {:?}",
        daemon.calls()
    );
}

#[test]
fn resume_with_explicit_id_skips_list() {
    let cwd = TempDir::new().unwrap();
    let daemon = FakeDaemon::start(|method, params| match method {
        METHOD_RUN_LIST => panic!("--resume com id não lista"),
        "run.get" => json!({"status":"PAUSED"}),
        METHOD_RUN_RESUME => resume_result(params["run_id"].as_str().unwrap_or("")),
        "session.attach" => sample_session("sess-lead-new"),
        "session.list" => json!([sample_session("sess-lead-new")]),
        _ => json!({}),
    });

    let out = run_octryx_in(
        daemon.data_dir(),
        &["claude", "--resume", "run-chosen"],
        Some(cwd.path()),
    );
    assert!(
        out.status.success(),
        "resume explícito: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let resume = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == METHOD_RUN_RESUME)
        .expect("run.resume");
    assert_eq!(resume.1["run_id"], "run-chosen");
    assert_eq!(resume.1["no_sandbox"], false);
}

#[test]
fn launcher_no_sandbox_both_positions_double_dash_and_resume_flag() {
    let cwd = TempDir::new().unwrap();

    // `octryx claude --no-sandbox`
    let daemon = FakeDaemon::start(|method, _params| match method {
        "session.spawn" => json!({
            "session_id": "sess-lead",
            "pid": 7,
            "native_session_id": null,
            "warnings": []
        }),
        "session.attach" => sample_session("sess-lead"),
        _ => json!({}),
    });
    let out = run_octryx_in(
        daemon.data_dir(),
        &["claude", "--no-sandbox", "--model", "opus"],
        Some(cwd.path()),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("sem o sandbox do Octryx"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let spawn = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == "session.spawn")
        .expect("session.spawn");
    assert_eq!(spawn.1["no_sandbox"], true);
    assert_eq!(spawn.1["extra_args"], json!(["--model", "opus"]));
    drop(daemon);

    // `octryx --no-sandbox claude`
    let daemon = FakeDaemon::start(|method, _params| match method {
        "session.spawn" => json!({
            "session_id": "sess-lead",
            "pid": 7,
            "native_session_id": null,
            "warnings": []
        }),
        "session.attach" => sample_session("sess-lead"),
        _ => json!({}),
    });
    let out = run_octryx_in(
        daemon.data_dir(),
        &["--no-sandbox", "claude", "--model", "opus"],
        Some(cwd.path()),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("sem o sandbox do Octryx"), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    let spawn = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == "session.spawn")
        .expect("session.spawn");
    assert_eq!(spawn.1["no_sandbox"], true);
    assert_eq!(spawn.1["extra_args"], json!(["--model", "opus"]));
    drop(daemon);

    // `octryx claude -- --no-sandbox`
    let daemon = FakeDaemon::start(|method, _params| match method {
        "session.spawn" => json!({
            "session_id": "sess-lead",
            "pid": 7,
            "native_session_id": null,
            "warnings": []
        }),
        "session.attach" => sample_session("sess-lead"),
        _ => json!({}),
    });
    let out = run_octryx_in(
        daemon.data_dir(),
        &["claude", "--", "--no-sandbox"],
        Some(cwd.path()),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("sem o sandbox"), "{stderr}");
    let spawn = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == "session.spawn")
        .expect("session.spawn");
    assert_eq!(spawn.1["no_sandbox"], false);
    assert_eq!(spawn.1["extra_args"], json!(["--", "--no-sandbox"]));
    drop(daemon);

    // `octryx claude --resume run-chosen --no-sandbox`
    let daemon = FakeDaemon::start(|method, params| match method {
        "run.get" => json!({"status":"PAUSED"}),
        METHOD_RUN_RESUME => resume_result(params["run_id"].as_str().unwrap_or("")),
        "session.attach" => sample_session("sess-lead-new"),
        _ => json!({}),
    });
    let out = run_octryx_in(
        daemon.data_dir(),
        &["claude", "--resume", "run-chosen", "--no-sandbox"],
        Some(cwd.path()),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("retomando o lead sem o sandbox"),
        "{stderr}"
    );
    let resume = daemon
        .calls()
        .into_iter()
        .find(|(m, _)| m == METHOD_RUN_RESUME)
        .expect("run.resume");
    assert_eq!(resume.1["run_id"], "run-chosen");
    assert_eq!(resume.1["no_sandbox"], true);
}

#[test]
fn waits_for_paused_and_never_resumes_an_active_run() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for target in ["PAUSED", "ACTIVE", "RESUMING"] {
        let cwd = TempDir::new().unwrap();
        let first = AtomicBool::new(true);
        let daemon = FakeDaemon::start(move |method, params| match method {
            "run.get" => {
                assert_eq!(params["run_id"], "run-chosen");
                let state = if first.swap(false, Ordering::SeqCst) {
                    "PAUSING"
                } else {
                    target
                };
                json!({"status":state})
            }
            METHOD_RUN_RESUME => resume_result("run-chosen"),
            "session.attach" => sample_session("sess-lead-new"),
            "session.list" => json!([sample_session("sess-lead-new")]),
            _ => json!({}),
        });
        let out = run_octryx_in(
            daemon.data_dir(),
            &["claude", "--resume", "run-chosen"],
            Some(cwd.path()),
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("PAUSING"), "{err}");
        assert_eq!(out.status.success(), target == "PAUSED", "{err}");
        assert_eq!(
            daemon
                .calls()
                .iter()
                .filter(|(m, _)| m == METHOD_RUN_RESUME)
                .count(),
            usize::from(target == "PAUSED")
        );
        if target != "PAUSED" {
            assert!(err.contains("attach --run run-chosen"), "{err}");
        }
    }
}

#[test]
fn continue_forwards_flags_only_when_restarting_the_lead() {
    for (name, flag, status) in [
        ("codex", "--yolo", "ACTIVE"),
        ("agy", "--dangerously-skip-permissions", "PAUSED"),
    ] {
        let cwd = TempDir::new().unwrap();
        let path = cwd.path().canonicalize().unwrap();
        std::fs::write(
            path.join("octryx.toml"),
            format!("[agents.{name}]\ncommand='/usr/bin/true'\nadapter='{name}'\n"),
        )
        .unwrap();
        let paused = run_json("run-one", "PAUSED", &path, Some("2026-11-20T15:00:00Z"));
        let current = if status == "ACTIVE" {
            run_json("run-one", status, &path, None)
        } else {
            paused.clone()
        };
        let daemon = FakeDaemon::start(move |method, _| match method {
            METHOD_RUN_LIST => json!([current.clone()]),
            METHOD_RUN_PAUSE => paused.clone(),
            METHOD_RUN_RESUME => resume_result("run-one"),
            "session.list" => json!([sample_session("sess-lead"), sample_session("sess-lead-new")]),
            "session.attach" => sample_session("sess-lead-new"),
            _ => json!({}),
        });
        let out = run_octryx_in(
            daemon.data_dir(),
            &[
                "continue", "run-one", "--with", name, flag, "--model", "a b",
            ],
            Some(cwd.path()),
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let calls = daemon.calls();
        assert_eq!(
            calls.iter().filter(|(m, _)| m == METHOD_RUN_PAUSE).count(),
            usize::from(status == "ACTIVE")
        );
        let args = &calls
            .iter()
            .find(|(m, _)| m == METHOD_RUN_RESUME)
            .unwrap()
            .1;
        assert_eq!(args["lead_args"], json!([flag, "--model", "a b"]));
        assert_eq!(args["lead_profile"], name);
        assert!(args["no_sandbox"].is_null());
    }
}

#[test]
fn continue_attaches_or_refuses_ambiguity_without_pausing() {
    let cwd = TempDir::new().unwrap();
    let path = cwd.path().canonicalize().unwrap();
    let daemon = FakeDaemon::start(move |method, _| match method {
        METHOD_RUN_LIST => json!([
            run_json("run-one", "ACTIVE", &path, None),
            run_json("run-two", "PAUSED", &path, None)
        ]),
        "session.list" => json!([sample_session("sess-lead")]),
        "session.attach" => sample_session("sess-lead"),
        _ => json!({}),
    });
    assert!(
        !run_octryx_in(daemon.data_dir(), &["continue"], Some(cwd.path()))
            .status
            .success()
    );
    assert!(
        run_octryx_in(
            daemon.data_dir(),
            &["continue", "run-one"],
            Some(cwd.path())
        )
        .status
        .success()
    );
    assert!(
        !daemon
            .calls()
            .iter()
            .any(|(m, _)| m == METHOD_RUN_PAUSE || m == METHOD_RUN_RESUME)
    );
}

fn conversation_run(id: &str, status: &str, cwd: &Path, at: &str, conversation: &str) -> Value {
    let mut run = run_json(id, status, cwd, Some(at));
    run["manifest"]["lead"]["native_session_id"] = json!(conversation);
    run["manifest"]["lead"]["profile"] = json!("agy");
    run
}

fn spawn_result() -> Value {
    json!({"session_id": "sess-lead", "pid": 7, "native_session_id": null, "warnings": []})
}

#[test]
fn launcher_conversation_id_resumes_the_newest_paused_run() {
    for (profile, args) in [
        ("agy", vec!["--yolo", "--conversation=conv-1"]),
        ("agy", vec!["--yolo", "--conversation", "conv-1"]),
        ("agy", vec!["--yolo", "-r", "conv-1"]),
        ("agy", vec!["--yolo", "--resume", "conv-1"]),
        ("claude", vec!["--yolo", "--resume=conv-1"]),
        ("codex", vec!["--yolo", "resume", "conv-1"]),
    ] {
        let cwd = TempDir::new().unwrap();
        let path = cwd.path().canonicalize().unwrap();
        let daemon = FakeDaemon::start(move |method, params| match method {
            METHOD_RUN_LIST => json!([
                conversation_run("run-old", "PAUSED", &path, "2026-11-20T15:00:00Z", "conv-1"),
                conversation_run("run-new", "PAUSED", &path, "2026-11-20T16:00:00Z", "conv-1"),
                conversation_run(
                    "run-other",
                    "PAUSED",
                    &path,
                    "2026-11-20T17:00:00Z",
                    "conv-2"
                ),
            ]),
            "session.list" => json!([]),
            "run.get" => json!({"status": "PAUSED"}),
            METHOD_RUN_RESUME => resume_result(params["run_id"].as_str().unwrap()),
            "session.attach" => sample_session("sess-lead-new"),
            _ => json!({}),
        });
        let mut all = vec![profile];
        all.extend(&args);
        let out = run_octryx_in(daemon.data_dir(), &all, Some(cwd.path()));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {err}");
        assert!(err.contains("run-new"), "{args:?}: {err}");
        let calls = daemon.calls();
        assert!(!calls.iter().any(|(m, _)| m == "session.spawn"), "{args:?}");
        let resume = &calls
            .iter()
            .find(|(m, _)| m == METHOD_RUN_RESUME)
            .expect("run.resume")
            .1;
        assert_eq!(resume["run_id"], "run-new", "{args:?}");
        assert_eq!(resume["lead_args"], json!(["--yolo"]), "{args:?}");
        // O perfil gravado na run é o que recupera a conversa.
        assert!(resume["lead_profile"].is_null(), "{args:?}");
    }
}

#[test]
fn launcher_conversation_id_refuses_a_conversation_already_open() {
    let cwd = TempDir::new().unwrap();
    let path = cwd.path().canonicalize().unwrap();
    let daemon = FakeDaemon::start(move |method, _| match method {
        METHOD_RUN_LIST => json!([
            conversation_run("run-old", "PAUSED", &path, "2026-11-20T15:00:00Z", "conv-1"),
            run_json("run-live", "ACTIVE", &path, None),
        ]),
        "session.list" => {
            let mut lead = sample_session("sess-lead");
            lead["native_session_id"] = json!("conv-1");
            json!([lead])
        }
        "run.get" => json!({"status": "ACTIVE"}),
        _ => json!({}),
    });
    let out = run_octryx_in(
        daemon.data_dir(),
        &["agy", "--conversation=conv-1"],
        Some(cwd.path()),
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{err}");
    assert!(err.contains("octryx attach --run run-live"), "{err}");
    assert!(
        !daemon
            .calls()
            .iter()
            .any(|(m, _)| m == METHOD_RUN_RESUME || m == "session.spawn")
    );
}

#[test]
fn launcher_conversation_id_without_a_matching_run_opens_a_new_one() {
    let other = TempDir::new().unwrap();
    for (case, args) in [
        ("desconhecida", vec!["--conversation=conv-9"]),
        ("encerrada", vec!["--conversation=conv-ended"]),
        ("outra pasta", vec!["--conversation=conv-far"]),
        ("depois de --", vec!["--", "--conversation=conv-1"]),
    ] {
        let cwd = TempDir::new().unwrap();
        let path = cwd.path().canonicalize().unwrap();
        let far = other.path().canonicalize().unwrap();
        let daemon = FakeDaemon::start(move |method, _| match method {
            METHOD_RUN_LIST => json!([
                conversation_run("run-one", "PAUSED", &path, "2026-11-20T15:00:00Z", "conv-1"),
                conversation_run(
                    "run-end",
                    "ENDED",
                    &path,
                    "2026-11-20T15:00:00Z",
                    "conv-ended"
                ),
                conversation_run(
                    "run-far",
                    "PAUSED",
                    &far,
                    "2026-11-20T15:00:00Z",
                    "conv-far"
                ),
            ]),
            "session.list" => json!([]),
            "session.spawn" => spawn_result(),
            "session.attach" => sample_session("sess-lead"),
            _ => json!({}),
        });
        let mut all = vec!["agy"];
        all.extend(&args);
        let out = run_octryx_in(daemon.data_dir(), &all, Some(cwd.path()));
        assert!(
            out.status.success(),
            "{case}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let calls = daemon.calls();
        assert!(!calls.iter().any(|(m, _)| m == METHOD_RUN_RESUME), "{case}");
        let spawn = &calls
            .iter()
            .find(|(m, _)| m == "session.spawn")
            .expect("session.spawn")
            .1;
        assert_eq!(spawn["extra_args"], json!(args), "{case}");
    }
}

#[test]
fn launcher_resume_unknown_conversation_id_is_rejected() {
    let other = TempDir::new().unwrap();
    for (case, args, id) in [
        (
            "desconhecida",
            vec!["--resume", "session-abc"],
            "session-abc",
        ),
        ("desconhecida =", vec!["--resume=conv-9"], "conv-9"),
        ("encerrada", vec!["--resume", "conv-ended"], "conv-ended"),
        ("outra pasta", vec!["--resume", "conv-far"], "conv-far"),
    ] {
        let cwd = TempDir::new().unwrap();
        let path = cwd.path().canonicalize().unwrap();
        let far = other.path().canonicalize().unwrap();
        let daemon = FakeDaemon::start(move |method, _| match method {
            METHOD_RUN_LIST => json!([
                conversation_run("run-one", "PAUSED", &path, "2026-11-20T15:00:00Z", "conv-1"),
                conversation_run(
                    "run-end",
                    "ENDED",
                    &path,
                    "2026-11-20T15:00:00Z",
                    "conv-ended"
                ),
                conversation_run(
                    "run-far",
                    "PAUSED",
                    &far,
                    "2026-11-20T15:00:00Z",
                    "conv-far"
                ),
            ]),
            "session.list" => json!([]),
            _ => json!({}),
        });
        let mut all = vec!["claude"];
        all.extend(&args);
        let out = run_octryx_in(daemon.data_dir(), &all, Some(cwd.path()));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{case}: {err}");
        assert!(
            err.contains(&format!("'{id}' não é id de run do Octryx (run-…)")),
            "{case}: {err}"
        );
        assert!(err.contains("Veja `octryx runs`"), "{case}: {err}");
        assert!(
            err.contains(&format!("`claude --resume {id}`")),
            "{case}: {err}"
        );
        assert!(
            !daemon
                .calls()
                .iter()
                .any(|(m, _)| m == METHOD_RUN_RESUME || m == "session.spawn"),
            "{case}"
        );
    }
}

#[test]
fn lead_exit_shows_how_to_continue_unless_the_run_ended() {
    for (status, shown) in [("PAUSING", true), ("PAUSED", true), ("ENDED", false)] {
        let cwd = TempDir::new().unwrap();
        let daemon = FakeDaemon::start(move |method, _| match method {
            METHOD_RUN_LIST | "session.list" => json!([]),
            "session.spawn" => spawn_result(),
            "session.attach" => {
                let mut session = sample_session("sess-lead");
                session["test_hangup"] = json!(true);
                session
            }
            "run.get" => json!({"status": status}),
            _ => json!({}),
        });
        let mut child = Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(daemon.data_dir())
            .args(["agy", "--dangerously-skip-permissions", "um pedido"])
            .current_dir(cwd.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Teclado aberto: só o fim da sessão encerra o cliente.
        let keyboard = child.stdin.take();
        let out = wait_output(child, Duration::from_secs(10));
        drop(keyboard);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("sessão sess-lead encerrada"), "{err}");
        assert_eq!(
            err.contains(
                "octryx continue run-sess-lead --with agy --dangerously-skip-permissions\n"
            ),
            shown,
            "{status}: {err}"
        );
    }
}

#[test]
fn runtime_offline_no_exec_does_not_start_daemon() {
    let dir = TempDir::new().unwrap();
    let out = run_octryx(
        dir.path(),
        &["--json", "doctor", "--no-harness-exec", "runtime"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["daemon"]["status"], "offline");
    assert!(result["claude_logged_in"].is_null());
    assert!(!dir.path().join("octryxd.lock").exists());
}

#[test]
fn update_marker_persists_until_paused_checkpoint_verified() {
    let cwd = TempDir::new().unwrap();
    let path = cwd.path().canonicalize().unwrap();
    let mut paused = run_json("run-one", "PAUSED", &path, Some("2026-11-20T15:00:00Z"));
    paused["manifest"]["lead"]["checkpoint_ref"] = json!("refs/octryx/checkpoints/run-one/lead/1");
    let daemon = FakeDaemon::start(move |method, _| match method {
        "system.ping" => json!({"version":env!("CARGO_PKG_VERSION")}),
        METHOD_RUN_LIST => json!([paused.clone()]),
        _ => json!({}),
    });
    let marker = daemon.data_dir().join(".verify-after-update");
    std::fs::write(&marker, "").unwrap();
    let check = || {
        run_octryx_in(
            daemon.data_dir(),
            &["continue", "run-missing"],
            Some(cwd.path()),
        )
    };
    assert!(!check().status.success());
    assert!(marker.exists());
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            "test",
        ],
        vec![
            "update-ref",
            "refs/octryx/checkpoints/run-one/lead/1",
            "HEAD",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(cwd.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let out = check();
    assert!(!out.status.success());
    assert!(!marker.exists(), "{}", String::from_utf8_lossy(&out.stderr));
}

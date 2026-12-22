//! Critérios de aceite da TASK-B2: spawn/sessions/kill/hook contra um servidor falso.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
                let params = req["params"].clone();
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

fn sample_session() -> Value {
    json!({
        "session_id": "sess-1",
        "profile": "claude",
        "adapter": "claude-code",
        "role": "lead",
        "state": {"state": "idle"},
        "pid": 4242,
        "workdir": "/tmp/work",
        "task_id": null,
        "native_session_id": null,
        "started_at": "2026-11-20T15:00:00Z",
        "ended_at": null,
        "end_reason": null,
        "sandbox": { "kind": "macos-seatbelt" },
        "attached_clients": 1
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

fn run_octryx_with(
    data_dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    stdin: Option<&str>,
) -> Output {
    let mut cmd = Command::new(octryx_bin());
    cmd.arg("--data-dir").arg(data_dir).args(args);
    for (key, value) in envs {
        cmd.env(key, value);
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

#[test]
fn spawn_sends_profile_env_and_extra_args() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, "session.spawn");
        json!({
            "session_id": "sess-1",
            "pid": 4242,
            "native_session_id": null,
            "warnings": ["exemplo"]
        })
    });
    let out = run_octryx_with(
        daemon.data_dir(),
        &[
            "spawn",
            "claude",
            "--role",
            "lead",
            "--workdir",
            "/tmp/octryx-b2-wd",
            "--task",
            "TASK-101",
            "--",
            "--permission-mode",
            "manual",
        ],
        &[("OCTRYX_B2_MARK", "from-cli")],
        None,
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sess-1"), "{stdout}");
    assert!(stdout.contains("4242"), "{stdout}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("exemplo"), "{stderr}");

    let (method, params) = daemon.last_request();
    assert_eq!(method, "session.spawn");
    assert_eq!(params["profile"], "claude");
    assert_eq!(params["role"], "lead");
    assert_eq!(params["workdir"], "/tmp/octryx-b2-wd");
    assert_eq!(params["task_id"], "TASK-101");
    assert_eq!(params["extra_args"], json!(["--permission-mode", "manual"]));
    assert_eq!(params["env"]["OCTRYX_B2_MARK"], "from-cli");
    assert!(params["cols"].as_u64().unwrap() >= 1);
    assert!(params["rows"].as_u64().unwrap() >= 1);
    assert_eq!(params["managed_worktree"], false);
}

#[test]
fn spawn_passes_managed_worktree() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, "session.spawn");
        json!({
            "session_id": "sess-wt",
            "pid": 7,
            "native_session_id": null,
            "warnings": []
        })
    });
    let out = run_octryx(
        daemon.data_dir(),
        &["spawn", "claude", "--managed-worktree"],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, params) = daemon.last_request();
    assert_eq!(params["managed_worktree"], true);
}

#[test]
fn spawn_no_sandbox_works_for_lead_respects_double_dash_and_refuses_worker() {
    let fake_spawn = || {
        FakeDaemon::start(|method, _params| {
            assert_eq!(method, "session.spawn");
            json!({
                "session_id": "sess-lead",
                "pid": 11,
                "native_session_id": null,
                "warnings": []
            })
        })
    };

    // `octryx spawn claude --role lead --no-sandbox`
    let daemon = fake_spawn();
    let out = run_octryx(
        daemon.data_dir(),
        &["spawn", "claude", "--role", "lead", "--no-sandbox"],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("--no-sandbox"), "{stderr}");
    let (_, params) = daemon.last_request();
    assert_eq!(params["no_sandbox"], true);
    assert_eq!(params["extra_args"], json!([]));
    drop(daemon);

    // `octryx --no-sandbox spawn claude --role lead`
    let daemon = fake_spawn();
    let out = run_octryx(
        daemon.data_dir(),
        &["--no-sandbox", "spawn", "claude", "--role", "lead"],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.contains("--no-sandbox"), "{stderr}");
    let (_, params) = daemon.last_request();
    assert_eq!(params["no_sandbox"], true);
    drop(daemon);

    // `octryx spawn claude --role lead -- --no-sandbox`
    let daemon = fake_spawn();
    let out = run_octryx(
        daemon.data_dir(),
        &["spawn", "claude", "--role", "lead", "--", "--no-sandbox"],
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (_, params) = daemon.last_request();
    assert_eq!(params["no_sandbox"], false);
    assert_eq!(params["extra_args"], json!(["--no-sandbox"]));
    let missing = daemon.data_dir().join("unused");
    drop(daemon);

    // Worker recusado nas duas posições (sem precisar do daemon).
    for args in [
        &["spawn", "claude", "--role", "worker", "--no-sandbox"][..],
        &["--no-sandbox", "spawn", "claude", "--role", "worker"][..],
    ] {
        let out = run_octryx(&missing, args);
        assert!(!out.status.success(), "deveria recusar worker: {args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("--role lead"), "{err}");
    }
}

#[test]
fn sessions_list_and_show_display_all_sandbox_kinds() {
    for kind in ["macos-seatbelt", "linux-landlock", "harness", "none"] {
        let mut s = sample_session();
        s["sandbox"] = json!({ "kind": kind, "reason": "motivo de teste" });
        let s_list = s.clone();
        let daemon = FakeDaemon::start(move |method, _params| {
            assert_eq!(method, "session.list");
            json!([s_list.clone()])
        });
        let list = run_octryx(daemon.data_dir(), &["sessions"]);
        assert!(
            list.status.success(),
            "{}",
            String::from_utf8_lossy(&list.stderr)
        );
        let list_out = String::from_utf8_lossy(&list.stdout);
        assert!(list_out.contains(&format!("sandbox={kind}")), "{list_out}");
        drop(daemon);

        let s_show = s.clone();
        let daemon = FakeDaemon::start(move |method, _params| {
            assert_eq!(method, "session.get");
            s_show.clone()
        });
        let show = run_octryx(daemon.data_dir(), &["sessions", "show", "sess-1"]);
        assert!(
            show.status.success(),
            "{}",
            String::from_utf8_lossy(&show.stderr)
        );
        let show_out = String::from_utf8_lossy(&show.stdout);
        assert!(show_out.contains(&format!("sandbox: {kind}")), "{show_out}");
        assert!(
            show_out.contains("sandbox_reason: motivo de teste"),
            "{show_out}"
        );
    }
}

#[test]
fn sessions_list_and_show_and_kill() {
    let daemon = FakeDaemon::start(|method, params| match method {
        "session.list" => {
            assert_eq!(params["include_exited"], true);
            json!([sample_session()])
        }
        "session.get" => {
            assert_eq!(params["session_id"], "sess-1");
            sample_session()
        }
        "session.kill" => {
            assert_eq!(params["session_id"], "sess-1");
            assert_eq!(params["grace_ms"], 750);
            json!({ "ok": true })
        }
        other => panic!("método inesperado {other}"),
    });

    let list = run_octryx(daemon.data_dir(), &["sessions", "--all"]);
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(list_out.contains("sess-1"), "{list_out}");
    assert!(list_out.contains("idle"), "{list_out}");
    assert!(list_out.contains("sandbox=macos-seatbelt"), "{list_out}");

    drop(daemon);
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, "session.list");
        json!([sample_session()])
    });
    let list = run_octryx(daemon.data_dir(), &["sessions", "--json"]);
    let listed: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(listed[0]["sandbox"]["kind"], "macos-seatbelt");

    drop(daemon);
    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, "session.get");
        assert_eq!(params["session_id"], "sess-1");
        sample_session()
    });
    let show = run_octryx(daemon.data_dir(), &["sessions", "show", "sess-1", "--json"]);
    assert!(
        show.status.success(),
        "{}",
        String::from_utf8_lossy(&show.stderr)
    );
    let shown: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(shown["session_id"], "sess-1");
    assert_eq!(shown["adapter"], "claude-code");
    assert_eq!(shown["sandbox"]["kind"], "macos-seatbelt");

    drop(daemon);
    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, "session.kill");
        assert_eq!(params["grace_ms"], 750);
        json!({ "ok": true })
    });
    let kill = run_octryx(daemon.data_dir(), &["kill", "sess-1", "--grace-ms", "750"]);
    assert!(
        kill.status.success(),
        "{}",
        String::from_utf8_lossy(&kill.stderr)
    );
    assert!(
        String::from_utf8_lossy(&kill.stdout).contains("sess-1"),
        "{}",
        String::from_utf8_lossy(&kill.stdout)
    );
}

#[test]
fn hook_reads_stdin_and_reports() {
    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, "hook.report");
        assert_eq!(params["token"], "tok-1");
        assert_eq!(params["harness"], "claude-code");
        assert_eq!(params["event"], "Stop");
        assert_eq!(params["payload"]["ok"], true);
        json!({
            "session_id": "sess-1",
            "state_change": {
                "state": {"state": "idle"},
                "source": "hook",
                "detail": "Stop"
            }
        })
    });
    let out = run_octryx_with(
        daemon.data_dir(),
        &["hook", "claude-code", "Stop"],
        &[("OCTRYX_SESSION_TOKEN", "tok-1")],
        Some(r#"{"ok":true}"#),
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sess-1"), "{stdout}");
    assert!(stdout.contains("idle"), "{stdout}");
}

#[test]
fn hook_codex_notify_uses_last_argument() {
    let payload = r#"{"type":"agent-turn-complete","thread-id":"thread-1"}"#;
    let daemon = FakeDaemon::start(move |method, params| {
        assert_eq!(method, "hook.report");
        assert_eq!(params["harness"], "codex");
        assert_eq!(params["event"], "notify");
        assert_eq!(params["payload"]["type"], "agent-turn-complete");
        assert_eq!(params["payload"]["thread-id"], "thread-1");
        json!({
            "session_id": "sess-1",
            "state_change": null
        })
    });
    let out = run_octryx_with(
        daemon.data_dir(),
        &["hook", "codex", "notify", payload],
        &[("OCTRYX_SESSION_TOKEN", "tok-codex")],
        None,
    );
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sem mudança"), "{stdout}");
}

#[test]
fn hook_with_daemon_down_exits_zero_under_two_seconds() {
    let dir = TempDir::new().unwrap();
    let started = Instant::now();
    let out = run_octryx_with(
        dir.path(),
        &["hook", "claude-code", "Stop"],
        &[("OCTRYX_SESSION_TOKEN", "tok-1")],
        Some("{}"),
    );
    let elapsed = started.elapsed();
    assert!(
        out.status.success(),
        "esperado exit 0, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(elapsed < Duration::from_secs(2), "hook demorou {elapsed:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.is_empty(), "erro deveria ir para stderr");
}

fn hook_decision_result(action: &str, reason: &str) -> Value {
    json!({
        "session_id": "sess-1",
        "state_change": null,
        "decision": {
            "action": action,
            "reason": reason,
            "rule": "deny_patterns"
        }
    })
}

fn run_pretool_hook(data_dir: &Path, harness: &str, stdin: &str) -> Output {
    run_octryx_with(
        data_dir,
        &["hook", harness, "PreToolUse"],
        &[("OCTRYX_SESSION_TOKEN", "tok-1")],
        Some(stdin),
    )
}

#[test]
fn hook_pretool_deny_exits_two_for_claude() {
    let daemon = FakeDaemon::start(|method, params| {
        assert_eq!(method, "hook.report");
        assert_eq!(params["event"], "PreToolUse");
        hook_decision_result("deny", "git push bloqueado pela política")
    });
    let out = run_pretool_hook(daemon.data_dir(), "claude-code", "{}");
    assert_eq!(
        out.status.code(),
        Some(2),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("git push bloqueado"), "{stderr}");
}

#[test]
fn hook_pretool_ask_exits_two_for_claude() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, "hook.report");
        hook_decision_result("ask", "requer aprovação humana")
    });
    let out = run_pretool_hook(daemon.data_dir(), "claude-code", "{}");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("requer aprovação humana"), "{stderr}");
}

#[test]
fn hook_pretool_allow_exits_zero_for_claude() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, "hook.report");
        hook_decision_result("allow", "ok")
    });
    let out = run_pretool_hook(daemon.data_dir(), "claude-code", "{}");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).is_empty());
}

#[test]
fn hook_pretool_emits_agy_decision_json() {
    let daemon = FakeDaemon::start(|method, _params| {
        assert_eq!(method, "hook.report");
        hook_decision_result("deny", "git push bloqueado")
    });
    let out = run_pretool_hook(daemon.data_dir(), "antigravity", "{}");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let body: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(body["decision"], "deny");
    assert_eq!(body["reason"], "git push bloqueado");
}

#[test]
fn hook_pretool_with_daemon_down_denies_under_two_seconds() {
    let dir = TempDir::new().unwrap();
    let started = Instant::now();
    let out = run_pretool_hook(dir.path(), "claude-code", "{}");
    let elapsed = started.elapsed();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("daemon indisponível"), "{stderr}");
    assert!(elapsed < Duration::from_secs(2), "hook demorou {elapsed:?}");
}

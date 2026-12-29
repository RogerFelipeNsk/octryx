//! TASK-B4: troca de sessão contra servidor falso (PTY) e auto-início do daemon real.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, kill as signal_process};
use nix::unistd::Pid;
use octryx_core::api::{AttachFrame, SystemPingResult};
use octryx_pty::{PtySession, SpawnSpec};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

fn octryxd_bin() -> PathBuf {
    let sibling = octryx_bin().with_file_name("octryxd");
    if sibling.exists() {
        return sibling;
    }
    let status = Command::new(env!("CARGO"))
        .args(["build", "--bin", "octryxd"])
        .status()
        .expect("compilar octryxd");
    assert!(status.success());
    sibling
}

fn sample(id: &str, profile: &str, role: &str, started: &str) -> Value {
    json!({
        "session_id": id,
        "profile": profile,
        "adapter": if profile=="claude" {"claude-code"}else{"pty-generic"},
        "role": role,
        "state": {"state": "idle"},
        "pid": 7,
        "workdir": "/tmp/work",
        "task_id": null,
        "native_session_id": null,
        "started_at": started,
        "ended_at": null,
        "end_reason": null,
        "attached_clients": 1
    })
}

struct FakeMux {
    dir: TempDir,
    spawn_params: Arc<Mutex<Option<Value>>>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for FakeMux {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl FakeMux {
    fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let sock = dir.path().join("octryxd.sock");
        let spawn_params = Arc::new(Mutex::new(None));
        let spawn_bg = Arc::clone(&spawn_params);
        let sessions = json!([
            sample("sess-lead", "claude", "lead", "2026-11-20T15:00:00Z"),
            sample("sess-w1", "agy", "worker", "2026-11-20T15:00:10Z"),
            sample("sess-w2", "codex", "worker", "2026-11-20T15:00:20Z"),
        ]);
        let handle = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::bind(&sock).unwrap();
                loop {
                    let Ok(Ok((stream, _))) =
                        tokio::time::timeout(Duration::from_secs(2), listener.accept()).await
                    else {
                        break;
                    };
                    let sessions = sessions.clone();
                    let spawn_bg = Arc::clone(&spawn_bg);
                    tokio::spawn(async move {
                        handle_conn(stream, sessions, spawn_bg).await;
                    });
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
            spawn_params,
            handle: Some(handle),
        }
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }
}

async fn handle_conn(
    stream: tokio::net::UnixStream,
    sessions: Value,
    spawn_params: Arc<Mutex<Option<Value>>>,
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
        let method = req["method"].as_str().unwrap_or("");
        let result = match method {
            "system.ping" => {
                json!({"version": "test", "uptime_ms": 1, "data_dir": "/tmp", "pid": 1234})
            }
            "session.spawn" => {
                *spawn_params.lock().unwrap() = Some(req["params"].clone());
                json!({
                    "session_id": "sess-lead",
                    "pid": 7,
                    "native_session_id": null,
                    "warnings": []
                })
            }
            "session.list" => sessions.clone(),
            "session.get" => sessions[0].clone(),
            "session.attach" => {
                let id = req["params"]["session_id"].as_str().unwrap_or("sess-lead");
                let hello = match id {
                    "sess-w1" => b"HELLO-W1".as_slice(),
                    "sess-w2" => b"HELLO-W2".as_slice(),
                    _ => b"HELLO-LEAD".as_slice(),
                };
                let info = sessions
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|s| s["session_id"] == id)
                    .unwrap();
                let resp = json!({"jsonrpc":"2.0","id":req["id"],"result":info});
                let mut packed = serde_json::to_vec(&resp).unwrap();
                packed.push(b'\n');
                packed.extend(AttachFrame::Data(hello.to_vec()).encode());
                if writer.write_all(&packed).await.is_err() {
                    return;
                }
                let _ = writer.flush().await;
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    match reader.read(&mut tmp).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            while let Ok(Some((frame, used))) = AttachFrame::decode(&buf) {
                                buf.drain(..used);
                                if let AttachFrame::Data(ref bytes) = frame {
                                    let reply = AttachFrame::Data(
                                        [b"FORWARDED:".as_slice(), bytes].concat(),
                                    )
                                    .encode();
                                    if writer.write_all(&reply).await.is_err() {
                                        return;
                                    }
                                }
                                if matches!(frame, AttachFrame::Detach) {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            _ => json!({}),
        };
        let resp = json!({"jsonrpc":"2.0","id":req["id"],"result":result});
        let mut out = serde_json::to_string(&resp).unwrap();
        out.push('\n');
        if writer.write_all(out.as_bytes()).await.is_err() {
            return;
        }
        let _ = writer.flush().await;
    }
}

fn spawn_launcher(data_dir: &Path) -> PtySession {
    PtySession::spawn(SpawnSpec {
        program: octryx_bin().display().to_string(),
        args: vec![
            "--data-dir".into(),
            data_dir.display().to_string(),
            "claude".into(),
        ],
        cwd: data_dir.to_path_buf(),
        env: vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            ("TERM".to_string(), "xterm-256color".to_string()),
            (
                "HOME".to_string(),
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()),
            ),
        ],
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 64 * 1024,
    })
    .expect("spawn launcher")
}

fn count_hay(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

#[test]
fn default_lead_waits_for_confirmation_and_respects_the_data_dir() {
    for approve in [false, true] {
        let daemon = FakeMux::start();
        let dir = daemon.data_dir();
        std::fs::write(dir.join("octryx.toml"), "[roles.lead]\nprofile = 'codex'\n").unwrap();
        let session = PtySession::spawn(SpawnSpec {
            program: octryx_bin().display().to_string(),
            args: vec![],
            cwd: dir.to_owned(),
            env: vec![
                ("HOME".into(), dir.display().to_string()),
                ("OCTRYX_DATA_DIR".into(), dir.display().to_string()),
                ("PATH".into(), dir.display().to_string()),
            ],
            cols: 120,
            rows: 24,
            raw_log: None,
            ring_capacity: 65536,
        })
        .unwrap();
        assert!(session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, b"[s/N]") == 1));
        assert!(daemon.spawn_params.lock().unwrap().is_none());
        if approve {
            session.write(b"s\r").unwrap();
            assert!(
                session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, b"HELLO-LEAD") >= 1)
            );
            assert_eq!(
                daemon.spawn_params.lock().unwrap().as_ref().unwrap()["profile"],
                "codex"
            );
            session.write(&[0x1d, b'd']).unwrap();
        } else {
            session.write(b"\r").unwrap();
        }
        assert!(session.wait_eof(Duration::from_secs(5)));
        assert_eq!(session.wait(), Some(0));
        assert_eq!(daemon.spawn_params.lock().unwrap().is_some(), approve);
    }
}

#[test]
fn launcher_switches_sessions_in_creation_order() {
    let daemon = FakeMux::start();
    let session = spawn_launcher(daemon.data_dir());
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, b"HELLO-LEAD") >= 1),
        "lead ausente: {:?}",
        String::from_utf8_lossy(&session.ring_snapshot())
    );
    let params = daemon.spawn_params.lock().unwrap().clone().expect("spawn");
    assert_eq!(params["profile"], "claude");
    assert_eq!(params["role"], "lead");

    session.write(&[0x1d, b'1']).unwrap();
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, b"HELLO-W1") >= 1),
        "worker 1 ausente: {:?}",
        String::from_utf8_lossy(&session.ring_snapshot())
    );

    session.write(&[0x1d, b'0']).unwrap();
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, b"HELLO-LEAD") >= 2),
        "retorno ao lead ausente: {:?}",
        String::from_utf8_lossy(&session.ring_snapshot())
    );

    session.write(&[0x1d, b'd']).unwrap();
    assert_eq!(session.wait(), Some(0));
}

struct DaemonKiller {
    data_dir: PathBuf,
    pid: Option<u32>,
}

impl DaemonKiller {
    fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            pid: None,
        }
    }

    fn stop(&mut self) -> bool {
        if self.pid.is_none() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.pid.is_none() && Instant::now() < deadline {
                self.pid = query_daemon_pid(&self.data_dir);
                if self.pid.is_none() {
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        match self.pid {
            Some(pid) => kill_octryxd(pid),
            None => true,
        }
    }
}

impl Drop for DaemonKiller {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn query_daemon_pid(data_dir: &Path) -> Option<u32> {
    let out = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .arg("--json")
        .arg("status")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let status: SystemPingResult = serde_json::from_slice(&out.stdout).ok()?;
    (status.pid > 0).then_some(status.pid)
}

fn process_is_gone(pid: u32) -> bool {
    matches!(
        signal_process(Pid::from_raw(pid as i32), None),
        Err(Errno::ESRCH)
    )
}

fn wait_for_process_exit(pid: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if process_is_gone(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    process_is_gone(pid)
}

fn kill_octryxd(pid: u32) -> bool {
    let pid = Pid::from_raw(pid as i32);
    let _ = signal_process(pid, Some(Signal::SIGTERM));
    if wait_for_process_exit(pid.as_raw() as u32, Duration::from_secs(3)) {
        return true;
    }
    let _ = signal_process(pid, Some(Signal::SIGKILL));
    wait_for_process_exit(pid.as_raw() as u32, Duration::from_secs(3))
}

fn daemon_failure_child() {
    if std::env::var_os("OCTRYX_LAUNCHER_FAILURE_CHILD").is_none() {
        return;
    }
    let _bin = octryxd_bin();
    let pid_file = std::env::var_os("OCTRYX_LAUNCHER_PID_FILE").expect("PID file path");
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut killer = DaemonKiller::new(data_dir.clone());
    let mut child = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("claude")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let pid = loop {
        if let Some(pid) = query_daemon_pid(&data_dir) {
            killer.pid = Some(pid);
            break pid;
        }
        if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
            panic!("daemon não ficou pronto no subprocesso de falha");
        }
        thread::sleep(Duration::from_millis(10));
    };
    std::fs::write(pid_file, pid.to_string()).unwrap();
    let _ = child.kill();
    let _ = child.wait();
    panic!("falha intencional para provar o cleanup via Drop");
}

#[test]
fn launcher_failure_cleanup_child() {
    daemon_failure_child();
}

#[test]
fn daemon_killer_stops_pid_during_test_unwind() {
    let pid_file = TempDir::new().unwrap();
    let pid_path = pid_file.path().join("daemon.pid");
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "launcher_failure_cleanup_child", "--nocapture"])
        .env("OCTRYX_LAUNCHER_FAILURE_CHILD", "1")
        .env("OCTRYX_LAUNCHER_PID_FILE", &pid_path)
        .output()
        .expect("executar subprocesso que falha intencionalmente");
    assert!(
        !output.status.success(),
        "subprocesso deveria falhar intencionalmente"
    );
    let pid: u32 = std::fs::read_to_string(pid_path)
        .expect("subprocesso registrou PID antes do panic")
        .parse()
        .expect("PID numérico");
    assert!(
        process_is_gone(pid),
        "daemon pid {pid} continuou vivo depois do unwind do teste"
    );
}

#[test]
fn launcher_starts_real_octryxd_and_leaves_no_orphans() {
    let _bin = octryxd_bin();
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut killer = DaemonKiller::new(data_dir.clone());

    let mut child = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("claude")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn octryx claude");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if data_dir.join("octryxd.sock").exists() {
            break;
        }
        if let Some(status) = child.try_wait().unwrap() {
            assert!(
                data_dir.join("octryxd.log").exists() || status.success(),
                "launcher saiu sem subir o daemon: {status}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "octryxd não criou o socket a tempo"
        );
        thread::sleep(Duration::from_millis(40));
    }

    let ping = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("--json")
        .arg("status")
        .output()
        .unwrap();
    assert!(
        ping.status.success(),
        "status após auto-início: {}",
        String::from_utf8_lossy(&ping.stderr)
    );
    let status: SystemPingResult = serde_json::from_slice(&ping.stdout).expect("status JSON");
    assert!(status.pid > 0, "daemon PID deve ser positivo");
    killer.pid = Some(status.pid);
    let human_status = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("status")
        .output()
        .unwrap();
    assert!(human_status.status.success());
    assert!(
        String::from_utf8_lossy(&human_status.stdout).contains(&format!("pid: {}", status.pid)),
        "status humano deve mostrar o PID: {}",
        String::from_utf8_lossy(&human_status.stdout)
    );
    assert!(data_dir.join("octryxd.log").exists());

    let _ = child.kill();
    let _ = child.wait();
    assert!(
        killer.stop(),
        "daemon pid {} não encerrou após SIGTERM/SIGKILL",
        status.pid
    );
    assert!(
        process_is_gone(status.pid),
        "daemon pid {} ainda existe",
        status.pid
    );
}

#[test]
fn mcp_and_unknown_profile_do_not_start_octryxd() {
    let _bin = octryxd_bin();
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mcp = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("mcp")
        .current_dir(&data_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        mcp.status.success(),
        "mcp com stdin vazio deveria sair 0: stderr={}",
        String::from_utf8_lossy(&mcp.stderr)
    );
    assert!(!data_dir.join("octryxd.sock").exists());

    let unknown = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("perfil-inexistente")
        .current_dir(&data_dir)
        .output()
        .unwrap();
    assert_eq!(
        unknown.status.code(),
        Some(1),
        "perfil desconhecido deveria sair 1"
    );
    let err = String::from_utf8_lossy(&unknown.stderr);
    assert!(err.contains("perfil desconhecido"), "{err}");
    assert!(err.contains("perfil-inexistente"), "{err}");
    assert!(!data_dir.join("octryxd.sock").exists());
    assert!(!data_dir.join("octryxd.log").exists());
}

/// Roda `octryx <perfil> <args>` em pasta vazia, com HOME e data dir temporários.
fn run_launcher_args(profile: &str, args: &[&str]) -> (std::process::Output, TempDir, PathBuf) {
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data = home.path().join("dados-octryx");
    let out = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(&data)
        .arg(profile)
        .args(args)
        .current_dir(work.path())
        .env("HOME", home.path())
        .env_remove("OCTRYX_DATA_DIR")
        .stdin(Stdio::null())
        .output()
        .expect("rodar octryx");
    // A pasta de trabalho precisa continuar vazia (nada de octryx.toml nem run).
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
    // Nenhum daemon subiu: o data dir nem chegou a ser criado.
    assert!(!data.exists(), "data dir não deveria existir");
    (out, home, data)
}

#[test]
fn launcher_help_prints_without_daemon_or_config() {
    for args in [
        vec!["--help"],
        vec!["-h"],
        vec!["--resume", "--help"],
        vec!["--no-sandbox", "-h"],
        vec!["--model", "opus", "--help"],
    ] {
        let (out, _home, _data) = run_launcher_args("claude", &args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        for trecho in ["--resume", "--no-sandbox", "octryx claude -- --help", "-- "] {
            assert!(stdout.contains(trecho), "{args:?} sem '{trecho}': {stdout}");
        }
    }
}

#[test]
fn launcher_help_is_not_shown_after_double_dash() {
    // Depois de `--` o argumento é do harness: o launcher segue o fluxo normal. Com um perfil
    // inexistente ele para antes de falar com qualquer daemon (nunca use `claude` aqui).
    for args in [vec!["--", "--help"], vec!["--resume", "--", "-h"]] {
        let (out, _home, _data) = run_launcher_args("perfil-inexistente", &args);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(!stdout.contains("Uso:"), "{args:?}: {stdout}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("perfil desconhecido"), "{args:?}: {stderr}");
    }
}

#[test]
fn live_login_uses_local_terminal_then_returns_to_same_pty() {
    exercise_login(false);
}

#[test]
fn attached_claude_can_cancel_or_renew_login() {
    exercise_login(true);
}

fn exercise_login(attach: bool) {
    use std::os::unix::fs::PermissionsExt;
    let daemon = FakeMux::start();
    let dir = daemon.data_dir();
    let fake = dir.join("claude");
    std::fs::write(
        &fake,
        r#"#!/bin/sh
[ "$PWD" != "$HOME" ] || exit 3
case "$*" in
 "auth login") echo local-login; read answer; [ "$answer" = dummy-auth ] ;;
 "auth status --json") echo '{"loggedIn":true,"private":"hidden-fixture"}' ;;
 *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut args = vec!["--data-dir".into(), dir.display().to_string()];
    if attach {
        args.extend(["attach".into(), "sess-lead".into()]);
    } else {
        args.push("claude".into());
    }
    let session = PtySession::spawn(SpawnSpec {
        program: octryx_bin().display().to_string(),
        args,
        cwd: dir.to_owned(),
        env: vec![
            ("PATH".into(), dir.display().to_string()),
            ("HOME".into(), dir.display().to_string()),
            ("TERM".into(), "xterm-256color".into()),
        ],
        cols: 100,
        rows: 24,
        raw_log: None,
        ring_capacity: 65536,
    })
    .unwrap();
    let seen = |text: &[u8]| {
        assert!(
            session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, text) > 0),
            "missing {}",
            String::from_utf8_lossy(text)
        )
    };
    seen(b"HELLO-LEAD");
    session.write(&[0x1d, b'r']).unwrap();
    seen(b"digite renovar");
    session.write(b"\r").unwrap();
    seen(b"Login cancelado");
    assert_eq!(count_hay(&session.ring_snapshot(), b"local-login"), 0);
    session.write(&[0x1d, b'r']).unwrap();
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| count_hay(b, b"digite renovar")
            == 2)
    );
    session.write(b"renovar\r").unwrap();
    seen(b"local-login");
    session.write(b"dummy-auth\r").unwrap();
    seen(b"Login confirmado");
    session.write(b"continue").unwrap();
    seen(b"FORWARDED:continue");
    let bytes = session.ring_snapshot();
    assert_eq!(count_hay(&bytes, b"HELLO-LEAD"), 1);
    assert_eq!(count_hay(&bytes, b"FORWARDED:"), 1);
    assert_eq!(count_hay(&bytes, b"hidden-fixture"), 0);
    session.write(&[0x1d, b'd']).unwrap();
    assert!(session.wait_eof(Duration::from_secs(5)));
    assert_eq!(session.wait(), Some(0));
}

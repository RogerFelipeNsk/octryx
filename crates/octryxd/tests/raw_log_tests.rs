//! Garante que `pty.raw.log` fica desligado por padrão e só grava com opt-in explícito
//! (configuração global `[daemon] raw_pty_log = true` ou `OCTRYX_RAW_PTY_LOG`).

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use octryx_core::SessionId;
use octryx_core::api::{
    AttachFrame, METHOD_SESSION_ATTACH, METHOD_SESSION_KILL, METHOD_SESSION_SPAWN,
    SessionAttachParams,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

struct DaemonProc {
    child: Option<Child>,
    sock: PathBuf,
}

impl DaemonProc {
    async fn start(data_dir: &Path, fake_home: &Path, raw_env: Option<&str>) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_octryxd"));
        cmd.arg("--data-dir")
            .arg(data_dir)
            .env("HOME", fake_home)
            .env("XDG_CONFIG_HOME", fake_home.join(".config"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        match raw_env {
            Some(val) => {
                cmd.env("OCTRYX_RAW_PTY_LOG", val);
            }
            None => {
                cmd.env_remove("OCTRYX_RAW_PTY_LOG");
            }
        }
        let child = cmd.spawn().expect("falha ao iniciar octryxd");
        let sock = data_dir.join("octryxd.sock");
        let proc_guard = Self {
            child: Some(child),
            sock,
        };

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if proc_guard.sock.exists() && UnixStream::connect(&proc_guard.sock).await.is_ok() {
                return proc_guard;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("socket {} não ficou pronto", proc_guard.sock.display());
    }

    async fn shutdown(mut self) {
        if let Some(mut child) = self.child.take() {
            let pid = child.id();
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if child.try_wait().unwrap().is_some() {
                    return;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for DaemonProc {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct RpcClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl RpcClient {
    async fn connect(sock: &Path) -> Self {
        let (r, w) = UnixStream::connect(sock).await.unwrap().into_split();
        Self {
            reader: BufReader::new(r),
            writer: w,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();

        let mut resp_line = String::new();
        self.reader.read_line(&mut resp_line).await.unwrap();
        serde_json::from_str(&resp_line).unwrap()
    }
}

fn write_fake_harness(path: &Path) {
    fs::write(
        path,
        r#"#!/usr/bin/env python3
import os, sys, time

marker = os.environ["MARKER"]
sys.stdout.write(marker + "\n")
sys.stdout.flush()

with open(os.environ["READY_FILE"], "w") as f:
    f.write("ok")

time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_project_config(workdir: &Path, script: &Path, extra_toml: &str) {
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"MARKER\", \"READY_FILE\"]\n\n{extra_toml}",
            script.display()
        ),
    )
    .unwrap();
}

fn write_global_config(fake_home: &Path, raw_pty_log: bool) {
    let cfg_path = fake_home.join(".config/octryx/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        cfg_path,
        format!(
            "[daemon]\nraw_pty_log = {raw_pty_log}\n\n[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n"
        ),
    )
    .unwrap();
}

async fn wait_for_file(path: &Path) {
    for _ in 0..200 {
        if path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi criado a tempo", path.display());
}

async fn wait_for_raw_log_contains(path: &Path, needle: &str) -> String {
    for _ in 0..200 {
        if let Ok(text) = fs::read_to_string(path)
            && text.contains(needle)
        {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let current = fs::read_to_string(path).unwrap_or_default();
    panic!(
        "pty.raw.log ({}) não recebeu {needle:?}; existe={} conteúdo={current:?}",
        path.display(),
        path.exists()
    );
}

async fn read_pty_replay(sock: &Path, session_id: &str) -> String {
    let (r, mut w) = UnixStream::connect(sock).await.unwrap().into_split();
    let mut reader = BufReader::new(r);
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": METHOD_SESSION_ATTACH,
        "params": SessionAttachParams {
            session_id: SessionId::new(session_id).unwrap(),
            cols: 80,
            rows: 24,
        },
    });
    let mut line = serde_json::to_string(&req).unwrap();
    line.push('\n');
    w.write_all(line.as_bytes()).await.unwrap();
    w.flush().await.unwrap();

    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).await.unwrap();
    let resp: Value = serde_json::from_str(&resp_line).unwrap();
    assert!(resp.get("error").is_none(), "attach falhou: {resp:?}");

    let mut pending = Vec::new();
    let mut collected = Vec::new();
    let mut chunk = [0u8; 4096];
    let overall_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut quiet_deadline = overall_deadline;
    loop {
        let now = tokio::time::Instant::now();
        let deadline = overall_deadline.min(quiet_deadline);
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, reader.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => {
                pending.extend_from_slice(&chunk[..n]);
                while let Ok(Some((frame, used))) = AttachFrame::decode(&pending) {
                    pending.drain(..used);
                    if let AttachFrame::Data(bytes) = frame {
                        collected.extend_from_slice(&bytes);
                        quiet_deadline = tokio::time::Instant::now() + Duration::from_millis(120);
                    }
                }
            }
        }
    }
    let _ = w.write_all(&AttachFrame::Detach.encode()).await;
    let _ = w.flush().await;
    String::from_utf8_lossy(&collected).into_owned()
}

fn spawn_params(
    workdir: &Path,
    session_id: &str,
    marker: &str,
    ready_file: &Path,
    extra_env: &[(&str, &str)],
) -> Value {
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    env.insert("MARKER".to_string(), marker.to_string());
    env.insert("READY_FILE".to_string(), ready_file.display().to_string());
    for (k, v) in extra_env {
        env.insert((*k).to_string(), (*v).to_string());
    }
    json!({
        "profile": "fake",
        "role": "worker",
        "workdir": workdir,
        "session_id": session_id,
        "env": env,
        "cols": 80,
        "rows": 24,
    })
}

async fn kill_session(rpc: &mut RpcClient, session_id: &str) {
    let _ = rpc
        .call(METHOD_SESSION_KILL, json!({ "session_id": session_id }))
        .await;
}

#[tokio::test]
async fn raw_log_disabled_by_default_and_ignores_caller_env() {
    let data = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let script = work.path().join("fake.py");
    write_fake_harness(&script);
    write_project_config(work.path(), &script, "");

    let daemon = DaemonProc::start(data.path(), home.path(), None).await;
    let mut rpc = RpcClient::connect(&daemon.sock).await;

    let ready = work.path().join("ready");
    let marker = "RAW_LOG_SENTINEL_DEFAULT";
    let resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            spawn_params(
                work.path(),
                "raw-off",
                marker,
                &ready,
                &[("OCTRYX_RAW_PTY_LOG", "1")],
            ),
        )
        .await;
    assert!(resp.get("error").is_none(), "spawn falhou: {resp:?}");

    wait_for_file(&ready).await;
    let replay = read_pty_replay(&daemon.sock, "raw-off").await;
    assert!(
        replay.contains(marker),
        "replay do PTY não recebeu marcador esperado: {replay:?}"
    );

    let raw_log_path = data
        .path()
        .join("sessions")
        .join("raw-off")
        .join("pty.raw.log");
    assert!(
        !raw_log_path.exists(),
        "pty.raw.log não deve ser criado por padrão: {}",
        raw_log_path.display()
    );

    kill_session(&mut rpc, "raw-off").await;
    daemon.shutdown().await;
}

#[tokio::test]
async fn raw_log_enabled_by_global_config() {
    let data = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let script = work.path().join("fake.py");
    write_fake_harness(&script);
    write_global_config(home.path(), true);
    write_project_config(work.path(), &script, "");

    let daemon = DaemonProc::start(data.path(), home.path(), None).await;
    let mut rpc = RpcClient::connect(&daemon.sock).await;

    let ready = work.path().join("ready");
    let marker = "RAW_LOG_SENTINEL_GLOBAL";
    let resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            spawn_params(work.path(), "raw-global", marker, &ready, &[]),
        )
        .await;
    assert!(resp.get("error").is_none(), "spawn falhou: {resp:?}");

    wait_for_file(&ready).await;
    let raw_log_path = data
        .path()
        .join("sessions")
        .join("raw-global")
        .join("pty.raw.log");
    let content = wait_for_raw_log_contains(&raw_log_path, marker).await;
    assert!(content.contains(marker));

    kill_session(&mut rpc, "raw-global").await;
    daemon.shutdown().await;
}

#[tokio::test]
async fn raw_log_enabled_by_daemon_env_var() {
    for (idx, val) in ["1", "TrUe"].iter().enumerate() {
        let data = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let script = work.path().join("fake.py");
        write_fake_harness(&script);
        write_project_config(work.path(), &script, "");

        let daemon = DaemonProc::start(data.path(), home.path(), Some(val)).await;
        let mut rpc = RpcClient::connect(&daemon.sock).await;

        let sid = format!("raw-env-{idx}");
        let ready = work.path().join("ready");
        let marker = format!("RAW_LOG_SENTINEL_ENV_{idx}");
        let resp = rpc
            .call(
                METHOD_SESSION_SPAWN,
                spawn_params(work.path(), &sid, &marker, &ready, &[]),
            )
            .await;
        assert!(resp.get("error").is_none(), "spawn falhou: {resp:?}");

        wait_for_file(&ready).await;
        let raw_log_path = data.path().join("sessions").join(&sid).join("pty.raw.log");
        let content = wait_for_raw_log_contains(&raw_log_path, &marker).await;
        assert!(content.contains(&marker));

        kill_session(&mut rpc, &sid).await;
        daemon.shutdown().await;
    }
}

#[tokio::test]
async fn raw_log_stays_disabled_for_falsy_daemon_env_values() {
    for (idx, val) in ["0", "false"].iter().enumerate() {
        let data = TempDir::new().unwrap();
        let home = TempDir::new().unwrap();
        let work = TempDir::new().unwrap();
        let script = work.path().join("fake.py");
        write_fake_harness(&script);
        write_project_config(work.path(), &script, "");

        let daemon = DaemonProc::start(data.path(), home.path(), Some(val)).await;
        let mut rpc = RpcClient::connect(&daemon.sock).await;

        let sid = format!("raw-env-off-{idx}");
        let ready = work.path().join("ready");
        let marker = format!("RAW_LOG_SENTINEL_OFF_{idx}");
        let resp = rpc
            .call(
                METHOD_SESSION_SPAWN,
                spawn_params(work.path(), &sid, &marker, &ready, &[]),
            )
            .await;
        assert!(resp.get("error").is_none(), "spawn falhou: {resp:?}");

        wait_for_file(&ready).await;
        let replay = read_pty_replay(&daemon.sock, &sid).await;
        assert!(
            replay.contains(&marker),
            "replay do PTY não recebeu marcador esperado para val={val:?}: {replay:?}"
        );

        let raw_log_path = data.path().join("sessions").join(&sid).join("pty.raw.log");
        assert!(
            !raw_log_path.exists(),
            "pty.raw.log não deve existir para OCTRYX_RAW_PTY_LOG={val:?}"
        );

        kill_session(&mut rpc, &sid).await;
        daemon.shutdown().await;
    }
}

#[tokio::test]
async fn project_config_cannot_enable_raw_pty_log_at_spawn() {
    let data = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let script = work.path().join("fake.py");
    write_fake_harness(&script);
    write_global_config(home.path(), false);
    write_project_config(work.path(), &script, "[daemon]\nraw_pty_log = true\n");

    let daemon = DaemonProc::start(data.path(), home.path(), None).await;
    let mut rpc = RpcClient::connect(&daemon.sock).await;

    let ready = work.path().join("ready");
    let resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            spawn_params(work.path(), "raw-denied", "NO_RUN", &ready, &[]),
        )
        .await;
    let err = resp["error"]["message"].as_str().unwrap_or_default();
    assert!(
        err.contains("daemon.raw_pty_log"),
        "esperava erro recusando daemon.raw_pty_log do projeto, veio: {resp:?}"
    );
    assert!(
        !data
            .path()
            .join("sessions")
            .join("raw-denied")
            .join("pty.raw.log")
            .exists()
    );

    daemon.shutdown().await;
}

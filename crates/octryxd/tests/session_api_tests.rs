use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::SessionState;
use octryx_core::api::{
    AttachFrame, ERR_INVALID_TOKEN, ERR_SESSION_EXITED, ERR_SESSION_NOT_FOUND, ERR_SPAWN_FAILED,
    METHOD_HOOK_REPORT, METHOD_SESSION_ATTACH, METHOD_SESSION_GET, METHOD_SESSION_KILL,
    METHOD_SESSION_LIST, METHOD_SESSION_SPAWN, SessionInfo, SessionSpawnResult,
};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn git_init(dir: &Path) {
    let status = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git init");
    assert!(status.success(), "git init falhou");
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct RpcClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl RpcClient {
    async fn connect(sock: &Path) -> Self {
        let stream = UnixStream::connect(sock).await.unwrap();
        let (r, w) = stream.into_split();
        Self {
            reader: BufReader::new(r),
            writer: w,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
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

    async fn attach(
        mut self,
        session_id: &str,
        cols: u16,
        rows: u16,
    ) -> (SessionInfo, AttachClient) {
        let resp = self
            .call(
                METHOD_SESSION_ATTACH,
                serde_json::json!({
                    "session_id": session_id,
                    "cols": cols,
                    "rows": rows,
                }),
            )
            .await;
        assert!(
            resp.get("error").is_none(),
            "session.attach falhou: {resp:?}"
        );
        let info: SessionInfo = serde_json::from_value(resp["result"].clone()).unwrap();
        let buf = self.reader.buffer().to_vec();
        let read_half = self.reader.into_inner();
        (
            info,
            AttachClient {
                read_half,
                write_half: self.writer,
                buf,
            },
        )
    }
}

struct AttachClient {
    read_half: tokio::net::unix::OwnedReadHalf,
    write_half: tokio::net::unix::OwnedWriteHalf,
    buf: Vec<u8>,
}

impl AttachClient {
    async fn send(&mut self, frame: &AttachFrame) {
        self.write_half.write_all(&frame.encode()).await.unwrap();
        self.write_half.flush().await.unwrap();
    }

    async fn send_raw(&mut self, raw: &[u8]) {
        self.write_half.write_all(raw).await.unwrap();
        self.write_half.flush().await.unwrap();
    }

    async fn next_frame(&mut self) -> Option<AttachFrame> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((frame, used)) = AttachFrame::decode(&self.buf).unwrap() {
                self.buf.drain(..used);
                return Some(frame);
            }
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!rem.is_zero(), "timeout aguardando AttachFrame");
            let mut tmp = [0u8; 4096];
            let n = tokio::time::timeout(rem, self.read_half.read(&mut tmp))
                .await
                .expect("timeout lendo frame")
                .unwrap();
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    async fn collect_data_until(&mut self, needle: &[u8]) -> Vec<u8> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let mut collected = Vec::new();
        while tokio::time::Instant::now() < deadline {
            if collected.windows(needle.len()).any(|w| w == needle) {
                return collected;
            }
            if let Some(AttachFrame::Data(bytes)) = self.next_frame().await {
                collected.extend_from_slice(&bytes);
            }
        }
        panic!(
            "não recebeu {:?} no attach; obtido: {:?}",
            String::from_utf8_lossy(needle),
            String::from_utf8_lossy(&collected)
        );
    }

    async fn expect_eof(&mut self) {
        let mut tmp = [0u8; 64];
        let res = tokio::time::timeout(Duration::from_secs(3), self.read_half.read(&mut tmp))
            .await
            .expect("timeout aguardando fechamento da conexão");
        match res {
            Ok(0) => {}
            Ok(n) => panic!("esperava EOF, recebeu {n} bytes"),
            Err(_) => {}
        }
    }
}

/// O arquivo aparece vazio antes de o processo filho gravar nele.
fn has_content(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.len() > 0)
}

#[tokio::test]
async fn session_rpc_methods_errors_and_claude_stop_hook() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();

    let token_dump = data_dir.path().join("claude_token.txt");
    let script = workdir.join("fake_claude.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("Claude fake ready\n")
sys.stdout.flush()
for _ in sys.stdin:
    pass
time.sleep(10)
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[policy]
lead_sandbox = "none"

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    // 1. Erro -32011 (ERR_SPAWN_FAILED): perfil desconhecido
    let bad_spawn = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "perfil_inexistente",
                "role": "worker",
                "workdir": workdir,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert_eq!(bad_spawn["error"]["code"], ERR_SPAWN_FAILED);

    // 2. Erro -32010 (ERR_SESSION_NOT_FOUND): get / kill / attach inexistentes
    assert_eq!(
        rpc.call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "nope" })
        )
        .await["error"]["code"],
        ERR_SESSION_NOT_FOUND
    );
    assert_eq!(
        rpc.call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "nope" })
        )
        .await["error"]["code"],
        ERR_SESSION_NOT_FOUND
    );
    assert_eq!(
        rpc.call(
            METHOD_SESSION_ATTACH,
            serde_json::json!({ "session_id": "nope", "cols": 80, "rows": 24 })
        )
        .await["error"]["code"],
        ERR_SESSION_NOT_FOUND
    );

    // 3. Spawn válido com claude-code
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());
    env.insert("TOKEN_OUT".to_string(), token_dump.display().to_string());

    let spawn_resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "claude",
                "role": "lead",
                "workdir": workdir,
                "session_id": "sess-claude-1",
                "env": env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");
    let spawn_res: SessionSpawnResult =
        serde_json::from_value(spawn_resp["result"].clone()).unwrap();
    assert_eq!(spawn_res.session_id.as_str(), "sess-claude-1");
    assert!(spawn_res.native_session_id.is_some());

    // Aguarda o token ser gravado pelo processo filho
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !has_content(&token_dump) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let token = fs::read_to_string(&token_dump).unwrap();
    assert!(!token.is_empty());

    // 4. Erro -32012 (ERR_INVALID_TOKEN): hook.report com token errado
    let bad_hook = rpc
        .call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": "token-invalido",
                "harness": "claude-code",
                "event": "Stop",
                "payload": {}
            }),
        )
        .await;
    assert_eq!(bad_hook["error"]["code"], ERR_INVALID_TOKEN);

    // 5. hook.report com UserPromptSubmit -> Busy, depois Stop real do fixture -> Idle
    let busy_hook = rpc
        .call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": token,
                "harness": "claude",
                "event": "UserPromptSubmit",
                "payload": {
                    "session_id": "session-1",
                    "hook_event_name": "UserPromptSubmit",
                    "prompt": "Reply with exactly OK"
                }
            }),
        )
        .await;
    assert_eq!(busy_hook["result"]["session_id"], "sess-claude-1");
    assert_eq!(
        busy_hook["result"]["state_change"]["state"]["state"],
        "busy"
    );

    // Payload real de Stop copiado do fixture crates/octryx-adapters/fixtures/claude-code/session.jsonl
    let stop_hook = rpc
        .call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": token,
                "harness": "claude",
                "event": "Stop",
                "payload": {
                    "session_id": "session-1",
                    "transcript_path": "/work/transcript.jsonl",
                    "cwd": "/work",
                    "scratchpad_dir": "/work/scratch",
                    "prompt_id": "prompt-1",
                    "permission_mode": "default",
                    "effort": {"level": "high"},
                    "hook_event_name": "Stop",
                    "stop_hook_active": false,
                    "last_assistant_message": "OK",
                    "background_tasks": [],
                    "session_crons": []
                }
            }),
        )
        .await;
    assert_eq!(stop_hook["result"]["session_id"], "sess-claude-1");
    assert_eq!(
        stop_hook["result"]["state_change"]["state"]["state"],
        "idle"
    );

    let info: SessionInfo = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "sess-claude-1" }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(info.state, SessionState::Idle);

    // session.list com sessão viva
    let listed: Vec<SessionInfo> =
        serde_json::from_value(rpc.call(METHOD_SESSION_LIST, Value::Null).await["result"].clone())
            .unwrap();
    assert_eq!(listed.len(), 1);

    // 6. session.kill encerra a sessão
    let killed: SessionInfo = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "sess-claude-1", "grace_ms": 100 }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(killed.state.is_exited());
    assert_eq!(killed.end_reason.as_deref(), Some("killed"));

    // session.list sem include_exited vs com include_exited
    let active_list: Vec<SessionInfo> = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_LIST,
            serde_json::json!({ "include_exited": false }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(active_list.is_empty());

    let full_list: Vec<SessionInfo> = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_LIST,
            serde_json::json!({ "include_exited": true }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(full_list.len(), 1);

    // 7. Erro -32013 (ERR_SESSION_EXITED): kill e attach em sessão já encerrada
    assert_eq!(
        rpc.call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "sess-claude-1" })
        )
        .await["error"]["code"],
        ERR_SESSION_EXITED
    );
    assert_eq!(
        rpc.call(
            METHOD_SESSION_ATTACH,
            serde_json::json!({ "session_id": "sess-claude-1", "cols": 80, "rows": 24 })
        )
        .await["error"]["code"],
        ERR_SESSION_EXITED
    );

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn attach_two_clients_resize_focus_detach_invalid_frame_and_exit() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    git_init(workdir);

    let script = workdir.join("fake_tty.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import os, shutil, sys

sys.stdout.write("\x1b]7501;state=idle\x07BOOT_READY\n")
sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if line.startswith("echo:"):
        sys.stdout.write("ECHO:" + line[5:] + "\n")
        sys.stdout.flush()
    elif line == "size":
        sz = shutil.get_terminal_size()
        # A quebra de linha pode chegar em outro frame antes do EOF de Detach.
        sys.stdout.write(f"SIZE={sz.columns}x{sz.lines};")
        sys.stdout.flush()
    elif line == "work":
        sys.stdout.write("\x1b]7501;state=working:app=codex\x07WORKING\n")
        sys.stdout.flush()
    elif line == "exit":
        sys.exit(5)
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[agents.codex]
command = "{}"
adapter = "codex"
env_allow = ["PATH"]
"#,
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

    let spawn = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "codex",
                "role": "worker",
                "workdir": workdir,
                "session_id": "sess-att",
                "env": env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn.get("error").is_none(), "{spawn:?}");

    // Cliente 1 conecta e recebe BOOT_READY (via redesenho ou fluxo ao vivo)
    let (_info1, mut c1) = RpcClient::connect(daemon.socket_path())
        .await
        .attach("sess-att", 80, 24)
        .await;
    let first_redraw = c1.next_frame().await.unwrap();
    let mut got_boot = match first_redraw {
        AttachFrame::Data(b) => b,
        other => panic!("esperava Data inicial, obteve {other:?}"),
    };
    if !got_boot.windows(10).any(|w| w == b"BOOT_READY") {
        got_boot.extend_from_slice(&c1.collect_data_until(b"BOOT_READY").await);
    }

    // Cliente 2 conecta com tamanho diferente; recebe redesenho com BOOT_READY
    let (info2, mut c2) = RpcClient::connect(daemon.socket_path())
        .await
        .attach("sess-att", 100, 30)
        .await;
    assert_eq!(info2.attached_clients, 2);
    let c2_redraw = match c2.next_frame().await.unwrap() {
        AttachFrame::Data(b) => b,
        other => panic!("esperava Data inicial em c2, obteve {other:?}"),
    };
    assert!(
        c2_redraw.windows(10).any(|w| w == b"BOOT_READY"),
        "redesenho de c2 sem BOOT_READY: {:?}",
        String::from_utf8_lossy(&c2_redraw)
    );

    // Data enviado por c1 chega ao processo e ambos recebem a saída
    c1.send(&AttachFrame::Data(b"echo:duplo\n".to_vec())).await;
    c1.collect_data_until(b"ECHO:duplo").await;
    c2.collect_data_until(b"ECHO:duplo").await;

    // Resize + Focus em c2 redimensiona o PTY
    c2.send(&AttachFrame::Resize {
        cols: 115,
        rows: 35,
    })
    .await;
    c2.send(&AttachFrame::Focus).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    c1.send(&AttachFrame::Data(b"size\n".to_vec())).await;
    c1.collect_data_until(b"SIZE=115x35;").await;
    c2.collect_data_until(b"SIZE=115x35;").await;

    // Cliente inválido envia frame desconhecido -> só a conexão dele cai; daemon e sessão seguem firmes
    let (_info_bad, mut bad_client) = RpcClient::connect(daemon.socket_path())
        .await
        .attach("sess-att", 80, 24)
        .await;
    let _ = bad_client.next_frame().await.unwrap();
    bad_client.send_raw(&[0x7f, 0, 0, 0, 0]).await;
    bad_client.expect_eof().await;
    drop(bad_client);

    // Daemon continua respondendo e c1/c2 seguem conectados
    let ping = rpc.call("system.ping", Value::Null).await;
    assert_eq!(ping["result"]["version"], env!("CARGO_PKG_VERSION"));

    // Detach de c1 não afeta c2 nem a sessão
    c1.send(&AttachFrame::Detach).await;
    c1.expect_eof().await;
    drop(c1);

    // Conecta c3 para validar que dois clientes ainda recebem Exit(Some(5))
    let (_info3, mut c3) = RpcClient::connect(daemon.socket_path())
        .await
        .attach("sess-att", 90, 25)
        .await;
    let _ = c3.next_frame().await.unwrap();

    // Verifica entrega de State(Busy) ao vivo e Exit(Some(5)) nos dois clientes
    c2.send(&AttachFrame::Data(b"work\n".to_vec())).await;
    let mut saw_busy_c2 = false;
    let mut saw_busy_c3 = false;
    for _ in 0..10 {
        if let Some(AttachFrame::State(SessionState::Busy)) = c2.next_frame().await {
            saw_busy_c2 = true;
            break;
        }
    }
    for _ in 0..10 {
        if let Some(AttachFrame::State(SessionState::Busy)) = c3.next_frame().await {
            saw_busy_c3 = true;
            break;
        }
    }
    assert!(
        saw_busy_c2 && saw_busy_c3,
        "State(Busy) não chegou aos dois clientes"
    );

    c2.send(&AttachFrame::Data(b"exit\n".to_vec())).await;
    let mut exit_c2 = None;
    for _ in 0..15 {
        match c2.next_frame().await {
            Some(AttachFrame::Exit(code)) => {
                exit_c2 = Some(code);
                break;
            }
            Some(_) => continue,
            None => break,
        }
    }
    let mut exit_c3 = None;
    for _ in 0..15 {
        match c3.next_frame().await {
            Some(AttachFrame::Exit(code)) => {
                exit_c3 = Some(code);
                break;
            }
            Some(_) => continue,
            None => break,
        }
    }
    assert_eq!(exit_c2, Some(Some(5)));
    assert_eq!(exit_c3, Some(Some(5)));

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_receives_daemon_data_dir_env_and_hook_reaches_custom_daemon() {
    let data_dir = tempfile::Builder::new()
        .prefix("oxdd-")
        .tempdir_in("/tmp")
        .unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();

    let hook_status = workdir.join("hook_result.json");
    let script = workdir.join("fake_claude_hook.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import json, os, socket, sys, time

data_dir = os.environ["OCTRYX_DATA_DIR"]
token = os.environ["OCTRYX_SESSION_TOKEN"]
sock_path = os.path.join(data_dir, "octryxd.sock")

req = {
    "jsonrpc": "2.0",
    "id": 1,
    "method": "hook.report",
    "params": {
        "token": token,
        "harness": "claude-code",
        "event": "Stop",
        "payload": {"session_id": "s-1", "hook_event_name": "Stop"}
    }
}

with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
    s.connect(sock_path)
    s.sendall((json.dumps(req) + "\n").encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk

with open(os.environ["HOOK_OUT"], "wb") as f:
    f.write(buf)

for _ in sys.stdin:
    pass
time.sleep(10)
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "HOOK_OUT", "OCTRYX_DATA_DIR"]
"#,
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());
    env.insert("HOOK_OUT".to_string(), hook_status.display().to_string());
    // Mesmo se o caller enviar um OCTRYX_DATA_DIR diferente, o daemon prevalece (H5).
    env.insert("OCTRYX_DATA_DIR".to_string(), "/tmp/wrong-dir".to_string());

    let spawn_resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "claude",
                "role": "worker",
                "workdir": workdir,
                "session_id": "sess-h5",
                "env": env,
                "cols": 80,
                "rows": 24,
                "managed_worktree": true,
            }),
        )
        .await;
    assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !has_content(&hook_status) && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        hook_status.exists(),
        "hook dentro da sessão não gravou resposta do daemon em OCTRYX_DATA_DIR"
    );

    let raw_reply = fs::read_to_string(&hook_status).unwrap();
    let hook_resp: Value = serde_json::from_str(raw_reply.trim()).unwrap();
    assert!(hook_resp.get("error").is_none(), "{hook_resp:?}");
    assert_eq!(hook_resp["result"]["session_id"], "sess-h5");
    assert_eq!(
        hook_resp["result"]["state_change"]["state"]["state"],
        "idle"
    );

    let info: SessionInfo = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "sess-h5" }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(info.state, SessionState::Idle);

    daemon.shutdown().await.unwrap();
}

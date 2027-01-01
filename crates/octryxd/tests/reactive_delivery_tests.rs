use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use octryx_bus::{EventBus, SqliteBus, SystemClock};
use octryx_core::api::{
    AgentMessageDeliveredPayload, AttachFrame, InboxReadResult, METHOD_EVENTS_WAIT,
    METHOD_HOOK_REPORT, METHOD_INBOX_READ, METHOD_MSG_SEND, METHOD_SESSION_ATTACH,
    METHOD_SESSION_SPAWN, MsgSendResult, SessionAttachParams, SessionSpawnParams,
};
use octryx_core::{SessionId, SessionRole, SubjectFilter};
use octryxd::{DaemonConfig, SessionService, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn write_fake_claude_harness(path: &Path) {
    fs::write(
        path,
        r#"#!/usr/bin/env python3
import os, sys

with open(os.environ["TOKEN_FILE"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))

log_path = os.environ["INPUT_LOG"]
sys.stdout.write("Claude fake ready\n")
sys.stdout.flush()

while True:
    line = sys.stdin.readline()
    if not line:
        break
    with open(log_path, "a") as f:
        f.write(line)
        f.flush()
"#,
    )
    .unwrap();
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
}

async fn wait_for_file_content(path: &Path) -> String {
    for _ in 0..100 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi preenchido", path.display());
}

async fn wait_until_log_contains(path: &Path, needle: &str) -> String {
    for _ in 0..150 {
        if let Ok(text) = fs::read_to_string(path)
            && text.contains(needle)
        {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let current = fs::read_to_string(path).unwrap_or_default();
    panic!("log não recebeu {needle:?}; conteúdo atual: {current:?}");
}

async fn spawn_claude_fake(
    rpc: &mut RpcClient,
    workdir: &Path,
    session_id: &str,
    role: SessionRole,
    token_file: &Path,
    input_log: &Path,
) -> String {
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    env.insert("TOKEN_FILE".to_string(), token_file.display().to_string());
    env.insert("INPUT_LOG".to_string(), input_log.display().to_string());

    let resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "claude",
                "role": role,
                "workdir": workdir,
                "session_id": session_id,
                "env": env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(resp.get("error").is_none(), "spawn falhou: {resp:?}");
    wait_for_file_content(token_file).await
}

async fn read_pty_replay(sock: &Path, session_id: &str) -> String {
    let stream = UnixStream::connect(sock).await.unwrap();
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let req = serde_json::json!({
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

async fn send_hook(rpc: &mut RpcClient, token: &str, event: &str, payload: Value) {
    let resp = rpc
        .call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": token,
                "harness": "claude-code",
                "event": event,
                "payload": payload,
            }),
        )
        .await;
    assert!(resp.get("error").is_none(), "hook {event} falhou: {resp:?}");
}

fn write_claude_toml(workdir: &Path, script: &Path) {
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[policy]\nlead_sandbox = \"none\"\n\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOKEN_FILE\", \"INPUT_LOG\"]\n",
            script.display()
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn reactive_delivery_handles_idle_busy_needs_attention_burst_and_all_channels() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake_claude.py");
    write_fake_claude_harness(&script);
    write_claude_toml(workdir, &script);

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let mut waiter_rpc = RpcClient::connect(daemon.socket_path()).await;

    let sender_log = out_tmp.path().join("sender.log");
    let target_log = data_dir.path().join("target.log");
    let sender_tok = spawn_claude_fake(
        &mut rpc,
        workdir,
        "sender-r",
        SessionRole::Worker,
        &out_tmp.path().join("sender.tok"),
        &sender_log,
    )
    .await;
    let target_tok = spawn_claude_fake(
        &mut rpc,
        workdir,
        "target-r",
        SessionRole::Lead,
        &data_dir.path().join("target.tok"),
        &target_log,
    )
    .await;

    // 1. Target chega a Idle -> mensagem injetada no terminal SEM o corpo.
    send_hook(
        &mut rpc,
        &target_tok,
        "SessionStart",
        serde_json::json!({ "source": "startup" }),
    )
    .await;

    let m1: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": sender_tok,
                "to": "target-r",
                "kind": "question",
                "body": "SEGREDO_IDLE_NAO_VAZAR",
                "expects_reply": true,
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();

    let after_idle = wait_until_log_contains(&target_log, "Use read_inbox.").await;
    assert!(
        after_idle.contains("[octryx] pergunta de sender-r"),
        "notificação inesperada: {after_idle:?}"
    );
    assert!(
        !after_idle.contains("SEGREDO_IDLE_NAO_VAZAR"),
        "corpo da mensagem vazou no terminal: {after_idle:?}"
    );
    let raw_log_path = data_dir
        .path()
        .join("sessions")
        .join("target-r")
        .join("pty.raw.log");
    assert!(
        !raw_log_path.exists(),
        "pty.raw.log não deve ser criado por padrão"
    );
    let pty_replay = read_pty_replay(daemon.socket_path(), "target-r").await;
    assert!(
        pty_replay.contains("Claude fake ready"),
        "replay do PTY não contém saída esperada: {pty_replay:?}"
    );
    assert!(
        !pty_replay.contains("SEGREDO_IDLE_NAO_VAZAR"),
        "corpo da mensagem vazou na saída do PTY: {pty_replay:?}"
    );

    // 2. Target vai para Busy -> 2 mensagens não são injetadas enquanto Busy.
    send_hook(
        &mut rpc,
        &target_tok,
        "UserPromptSubmit",
        serde_json::json!({}),
    )
    .await;
    let lines_before_busy = after_idle.lines().count();

    rpc.call(
        METHOD_MSG_SEND,
        serde_json::json!({
            "token": sender_tok,
            "to": "target-r",
            "kind": "info",
            "body": "CORPO_BUSY_1",
        }),
    )
    .await;

    // Target ainda Busy envia algo e recebe carona (piggyback) das 2 mensagens não lidas.
    let pig_send: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": target_tok,
                "to": "sender-r",
                "kind": "info",
                "body": "pong",
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(pig_send.unread, 2);
    let repeated = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": target_tok, "to":"sender-r", "kind":"info", "body":"pong 2"
            }),
        )
        .await;
    assert_eq!(repeated["result"]["unread"], 2);

    // Target vai para NeedsAttention -> mais 1 mensagem, NUNCA injeta.
    send_hook(
        &mut rpc,
        &target_tok,
        "Notification",
        serde_json::json!({ "notification_type": "permission_prompt" }),
    )
    .await;
    rpc.call(
        METHOD_MSG_SEND,
        serde_json::json!({
            "token": sender_tok,
            "to": "target-r",
            "kind": "progress",
            "body": "CORPO_NEEDS_ATTENTION_2",
        }),
    )
    .await;

    tokio::time::sleep(Duration::from_millis(150)).await;
    let during_busy_na = fs::read_to_string(&target_log).unwrap_or_default();
    assert_eq!(
        during_busy_na.lines().count(),
        lines_before_busy,
        "não deveria injetar em Busy ou NeedsAttention: {during_busy_na:?}"
    );

    // 3. Target volta a Idle (Stop) -> 2 mensagens pendentes viram UMA única notificação.
    send_hook(&mut rpc, &target_tok, "Stop", serde_json::json!({})).await;
    let after_return_idle = wait_until_log_contains(&target_log, "2 mensagens pendentes").await;
    assert_eq!(
        after_return_idle.lines().count(),
        lines_before_busy + 1,
        "rajada deveria gerar exatamente 1 notificação: {after_return_idle:?}"
    );
    assert!(!after_return_idle.contains("CORPO_BUSY_1"));
    assert!(!after_return_idle.contains("CORPO_NEEDS_ATTENTION_2"));

    // 4. Target lê inbox -> canal "read".
    let read_res: InboxReadResult = serde_json::from_value(
        rpc.call(
            METHOD_INBOX_READ,
            serde_json::json!({ "token": target_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(read_res.items.len(), 3);
    assert_eq!(read_res.items[0].message_id, m1.message_id);

    // 5. Target bloqueia em events.wait -> entrega por "wait", sem injetar no terminal.
    let lines_before_wait = after_return_idle.lines().count();
    let target_tok_clone = target_tok.clone();
    let wait_task = tokio::spawn(async move {
        waiter_rpc
            .call(
                METHOD_EVENTS_WAIT,
                serde_json::json!({
                    "token": target_tok_clone,
                    "timeout_ms": 10_000,
                }),
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let m4: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": sender_tok,
                "to": "target-r",
                "kind": "info",
                "body": "VIA_WAIT",
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();

    let wait_resp = tokio::time::timeout(Duration::from_secs(2), wait_task)
        .await
        .unwrap()
        .unwrap();
    let wait_res: InboxReadResult = serde_json::from_value(wait_resp["result"].clone()).unwrap();
    assert_eq!(wait_res.items.len(), 1);
    assert_eq!(wait_res.items[0].message_id, m4.message_id);

    tokio::time::sleep(Duration::from_millis(100)).await;
    let after_wait_log = fs::read_to_string(&target_log).unwrap_or_default();
    assert_eq!(
        after_wait_log.lines().count(),
        lines_before_wait,
        "mensagem entregue por events.wait não deveria injetar notificação no terminal"
    );

    let traffic = daemon
        .sessions()
        .metrics(&SessionId::new("target-r").unwrap())
        .await
        .unwrap()
        .traffic;
    assert_eq!(traffic.channels["piggyback"].messages, 2);
    assert_eq!(traffic.channels["read"].bodies, 3);
    assert_eq!(traffic.channels["wait"].bodies, 1);
    assert_eq!(traffic.channels["inject"].bodies, 0);
    assert_eq!((traffic.distinct_bodies, traffic.repeated_bodies), (4, 0));

    // 6. Confirma eventos agents.target-r.message_delivered com os 4 canais.
    let delivered_events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("agents.target-r.message_delivered").unwrap(),
            Some(1),
            50,
        )
        .await
        .unwrap();
    let channels: HashSet<String> = delivered_events
        .into_iter()
        .map(|s| {
            serde_json::from_value::<AgentMessageDeliveredPayload>(s.event.payload)
                .unwrap()
                .channel
        })
        .collect();
    for expected in ["inject", "piggyback", "read", "wait"] {
        assert!(
            channels.contains(expected),
            "canal '{expected}' ausente em {channels:?}"
        );
    }

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn human_typing_arbitration_defers_notification_injection() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake_claude.py");
    write_fake_claude_harness(&script);
    write_claude_toml(workdir, &script);

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let mut attach_rpc = RpcClient::connect(daemon.socket_path()).await;

    let sender_tok = spawn_claude_fake(
        &mut rpc,
        workdir,
        "sender-h",
        SessionRole::Worker,
        &out_tmp.path().join("sender.tok"),
        &out_tmp.path().join("sender.log"),
    )
    .await;
    let target_log = data_dir.path().join("target.log");
    let target_tok = spawn_claude_fake(
        &mut rpc,
        workdir,
        "target-h",
        SessionRole::Lead,
        &data_dir.path().join("target.tok"),
        &target_log,
    )
    .await;

    send_hook(
        &mut rpc,
        &target_tok,
        "SessionStart",
        serde_json::json!({ "source": "startup" }),
    )
    .await;

    // Cliente attach digita como humano -> ativa janela de arbitragem de 2s.
    let attach_resp = attach_rpc
        .call(
            METHOD_SESSION_ATTACH,
            serde_json::to_value(SessionAttachParams {
                session_id: SessionId::new("target-h").unwrap(),
                cols: 80,
                rows: 24,
            })
            .unwrap(),
        )
        .await;
    assert!(attach_resp.get("error").is_none());
    attach_rpc
        .writer
        .write_all(&AttachFrame::Data(b"a".to_vec()).encode())
        .await
        .unwrap();
    attach_rpc.writer.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    rpc.call(
        METHOD_MSG_SEND,
        serde_json::json!({
            "token": sender_tok,
            "to": "target-h",
            "kind": "info",
            "body": "adiado",
        }),
    )
    .await;

    // Durante a janela de arbitragem (~2s), a notificação não deve ser injetada.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let early = fs::read_to_string(&target_log).unwrap_or_default();
    assert!(
        !early.contains("[octryx]"),
        "não deveria injetar durante digitação humana: {early:?}"
    );

    // Após os 2s expirarem, a notificação é entregue.
    let later = wait_until_log_contains(&target_log, "[octryx] mensagem de sender-h").await;
    assert!(later.contains("Use read_inbox."));

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn initial_prompt_is_injected_once_on_first_idle() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake_claude.py");
    write_fake_claude_harness(&script);
    write_claude_toml(workdir, &script);

    let bus: Arc<dyn EventBus> =
        Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
    let service = SessionService::new(bus, Arc::new(SystemClock), data_dir.path().to_path_buf());

    let tok_file = out_tmp.path().join("worker.tok");
    let input_log = out_tmp.path().join("worker.log");
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    env.insert("TOKEN_FILE".to_string(), tok_file.display().to_string());
    env.insert("INPUT_LOG".to_string(), input_log.display().to_string());

    service
        .spawn_with_prompt(
            SessionSpawnParams {
                profile: "claude".to_string(),
                role: SessionRole::Worker,
                workdir: workdir.to_path_buf(),
                session_id: Some(SessionId::new("worker-prompt").unwrap()),
                task_id: None,
                extra_args: vec![],
                env,
                cols: 80,
                rows: 24,
                managed_worktree: false,
                no_sandbox: false,
            },
            Some("Implemente a funcao X".to_string()),
            None,
        )
        .await
        .unwrap();

    let token = wait_for_file_content(&tok_file).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before_idle = fs::read_to_string(&input_log).unwrap_or_default();
    assert!(
        before_idle.is_empty(),
        "não deveria injetar antes de Idle: {before_idle:?}"
    );

    // Primeira chegada a Idle -> injeta o prompt inicial.
    service
        .report_hook_params(octryx_core::api::HookReportParams {
            token: token.clone(),
            harness: "claude-code".to_string(),
            event: "SessionStart".to_string(),
            payload: serde_json::json!({ "source": "startup" }),
        })
        .await
        .unwrap();

    let after_first_idle = wait_until_log_contains(&input_log, "Implemente a funcao X").await;
    assert_eq!(after_first_idle.matches("Implemente a funcao X").count(), 1);

    // Volta a Busy e depois Idle de novo -> não reinjeta.
    service
        .report_hook_params(octryx_core::api::HookReportParams {
            token: token.clone(),
            harness: "claude-code".to_string(),
            event: "UserPromptSubmit".to_string(),
            payload: serde_json::json!({}),
        })
        .await
        .unwrap();
    service
        .report_hook_params(octryx_core::api::HookReportParams {
            token,
            harness: "claude-code".to_string(),
            event: "Stop".to_string(),
            payload: serde_json::json!({}),
        })
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(150)).await;
    let after_second_idle = fs::read_to_string(&input_log).unwrap_or_default();
    assert_eq!(
        after_second_idle.matches("Implemente a funcao X").count(),
        1,
        "prompt inicial foi reinjetado: {after_second_idle:?}"
    );

    service.shutdown_all().await;
}

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use octryx_bus::{EventBus, ManualClock, SqliteBus};
use octryx_core::api::{
    ERR_FORBIDDEN, ERR_GUARDRAIL, ERR_INVALID_TOKEN, InboxReadResult, METHOD_AGENT_SPAWN,
    METHOD_AGENT_STATUS, METHOD_AGENT_TASK_CREATE, METHOD_AGENT_WHOAMI, METHOD_EVENTS_WAIT,
    METHOD_INBOX_ACK, METHOD_INBOX_READ, METHOD_MSG_REPLY, METHOD_MSG_SEND, METHOD_SESSION_SPAWN,
    MsgSendResult, WhoAmIResult, tools,
};
use octryx_core::{EventId, Participant, SessionRole, SubjectFilter};
use octryxd::{DaemonConfig, start_daemon, start_daemon_with_bus};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn write_fake_harness(path: &Path) {
    fs::write(
        path,
        "#!/bin/sh\nprintenv OCTRYX_SESSION_TOKEN > \"$TOKEN_FILE\"\nsleep 30\n",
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

async fn spawn_fake_session(
    rpc: &mut RpcClient,
    workdir: &Path,
    session_id: &str,
    role: SessionRole,
    token_file: &Path,
) -> String {
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    env.insert("TOKEN_FILE".to_string(), token_file.display().to_string());

    let resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": role,
                "workdir": workdir,
                "session_id": session_id,
                "env": env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(
        resp.get("error").is_none(),
        "spawn de {session_id} falhou: {resp:?}"
    );

    for _ in 0..100 {
        if let Ok(tok) = fs::read_to_string(token_file) {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("token não gravado em {}", token_file.display());
}

fn write_test_toml(workdir: &Path, script: &Path, extra_toml: &str) {
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "{extra_toml}\n[policy]\nlead_sandbox = \"none\"\n\n[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOKEN_FILE\"]\n",
            script.display()
        ),
    )
    .unwrap();
}

#[tokio::test]
async fn ask_and_reply_flow_preserves_correlation_causation_depth_and_source() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake.sh");
    write_fake_harness(&script);
    write_test_toml(workdir, &script, "");

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let lead_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "lead-1",
        SessionRole::Lead,
        &data_dir.path().join("lead.tok"),
    )
    .await;
    let worker_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "worker-1",
        SessionRole::Worker,
        &out_tmp.path().join("worker.tok"),
    )
    .await;

    let who_lead: WhoAmIResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_WHOAMI,
            serde_json::json!({ "token": lead_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(who_lead.session_id.as_str(), "lead-1");
    assert_eq!(who_lead.role, SessionRole::Lead);
    assert!(who_lead.tools.iter().any(|t| t == tools::SPAWN_AGENT));

    let who_worker: WhoAmIResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_WHOAMI,
            serde_json::json!({ "token": worker_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(who_worker.session_id.as_str(), "worker-1");
    assert_eq!(who_worker.role, SessionRole::Worker);
    assert!(!who_worker.tools.iter().any(|t| t == tools::SPAWN_AGENT));

    // Worker pergunta ao lead (por session_id).
    let ask_resp = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": worker_tok,
                "to": "lead-1",
                "kind": "question",
                "body": "JWT ou sessão?",
                "refs": { "files": ["src/auth.rs"] },
                "expects_reply": true,
            }),
        )
        .await;
    assert!(ask_resp.get("error").is_none(), "ask falhou: {ask_resp:?}");
    let ask_res: MsgSendResult = serde_json::from_value(ask_resp["result"].clone()).unwrap();
    assert_eq!(ask_res.unread, 0);

    // Lead lê o inbox, verifica conteúdo e confirma.
    let lead_read_resp = rpc
        .call(METHOD_INBOX_READ, serde_json::json!({ "token": lead_tok }))
        .await;
    let lead_read: InboxReadResult =
        serde_json::from_value(lead_read_resp["result"].clone()).unwrap();
    assert_eq!(lead_read.items.len(), 1);
    assert_eq!(lead_read.unread, 0);
    assert_eq!(lead_read.items[0].message_id, ask_res.message_id);
    assert_eq!(lead_read.items[0].from, "worker-1");
    assert!(lead_read.items[0].expects_reply);
    assert_eq!(lead_read.items[0].body, "JWT ou sessão?");
    assert_eq!(lead_read.items[0].refs.files, vec!["src/auth.rs"]);

    let ack_resp = rpc
        .call(
            METHOD_INBOX_ACK,
            serde_json::json!({
                "token": lead_tok,
                "message_ids": [ask_res.message_id],
            }),
        )
        .await;
    assert!(ack_resp.get("error").is_none(), "ack falhou: {ack_resp:?}");
    assert_eq!(ack_resp["result"]["unread"], 0);

    // Lead responde à pergunta.
    let reply_resp = rpc
        .call(
            METHOD_MSG_REPLY,
            serde_json::json!({
                "token": lead_tok,
                "message_id": ask_res.message_id,
                "body": "Use JWT com 15 min.",
            }),
        )
        .await;
    assert!(
        reply_resp.get("error").is_none(),
        "reply falhou: {reply_resp:?}"
    );
    let reply_res: MsgSendResult = serde_json::from_value(reply_resp["result"].clone()).unwrap();
    assert_eq!(reply_res.unread, 0);

    // Worker lê a resposta.
    let worker_read: InboxReadResult = serde_json::from_value(
        rpc.call(
            METHOD_INBOX_READ,
            serde_json::json!({ "token": worker_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(worker_read.items.len(), 1);
    assert_eq!(worker_read.items[0].message_id, reply_res.message_id);
    assert_eq!(worker_read.items[0].from, "lead-1");
    assert_eq!(
        worker_read.items[0].correlation_id,
        Some(ask_res.message_id)
    );
    assert_eq!(worker_read.items[0].body, "Use JWT com 15 min.");

    // Verifica eventos persistidos no bus (I2).
    let events = daemon
        .bus()
        .list(&SubjectFilter::parse("msgs.>").unwrap(), Some(1), 20)
        .await
        .unwrap();
    assert_eq!(events.len(), 2);

    let ev_ask = &events[0].event;
    assert_eq!(ev_ask.subject.as_str(), "msgs.lead-1");
    assert_eq!(ev_ask.source, Participant::Agent("worker-1".into()));
    assert_eq!(ev_ask.depth, 0);
    assert_eq!(ev_ask.correlation_id, None);
    assert_eq!(ev_ask.causation_id, None);

    let ev_reply = &events[1].event;
    assert_eq!(ev_reply.subject.as_str(), "msgs.worker-1");
    assert_eq!(ev_reply.source, Participant::Agent("lead-1".into()));
    assert_eq!(ev_reply.depth, 1);
    assert_eq!(ev_reply.correlation_id, Some(ask_res.message_id));
    assert_eq!(ev_reply.causation_id, Some(ask_res.message_id));

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn permissions_and_invalid_tokens_are_enforced_by_daemon() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake.sh");
    write_fake_harness(&script);
    write_test_toml(workdir, &script, "");

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let lead_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "lead-p",
        SessionRole::Lead,
        &data_dir.path().join("lead.tok"),
    )
    .await;
    let worker_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "worker-p",
        SessionRole::Worker,
        &out_tmp.path().join("worker.tok"),
    )
    .await;
    let reviewer_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "rev-p",
        SessionRole::Reviewer,
        &data_dir.path().join("rev.tok"),
    )
    .await;

    // Worker tentando tools exclusivas de lead -> ERR_FORBIDDEN.
    let spawn_err = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": worker_tok,
                "profile": "custom",
            }),
        )
        .await;
    assert_eq!(spawn_err["error"]["code"], ERR_FORBIDDEN);

    let task_err = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": worker_tok,
                "task": {
                    "id": "T-1",
                    "goal": "teste",
                    "acceptance": ["ok"],
                    "allowed_paths": ["src/**"],
                }
            }),
        )
        .await;
    assert_eq!(task_err["error"]["code"], ERR_FORBIDDEN);

    // Reviewer não pode enviar nem ler inbox -> ERR_FORBIDDEN, mas whoami retorna [].
    let rev_who: WhoAmIResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_WHOAMI,
            serde_json::json!({ "token": reviewer_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(rev_who.tools.is_empty());
    assert_eq!(
        rpc.call(
            METHOD_INBOX_READ,
            serde_json::json!({ "token": reviewer_tok })
        )
        .await["error"]["code"],
        ERR_FORBIDDEN
    );

    // Token inválido em todos os métodos -> ERR_INVALID_TOKEN.
    let bad = "token-inexistente";
    assert_eq!(
        rpc.call(METHOD_AGENT_WHOAMI, serde_json::json!({ "token": bad }))
            .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({ "token": bad, "to": "human", "kind": "info", "body": "x" })
        )
        .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(
            METHOD_MSG_REPLY,
            serde_json::json!({ "token": bad, "message_id": EventId::new(), "body": "x" })
        )
        .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(METHOD_INBOX_READ, serde_json::json!({ "token": bad }))
            .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(
            METHOD_INBOX_ACK,
            serde_json::json!({ "token": bad, "message_ids": [] })
        )
        .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(
            METHOD_EVENTS_WAIT,
            serde_json::json!({ "token": bad, "timeout_ms": 100 })
        )
        .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": bad, "profile": "custom" })
        )
        .await["error"]["code"],
        ERR_INVALID_TOKEN
    );
    assert_eq!(
        rpc.call(METHOD_AGENT_STATUS, serde_json::json!({ "token": bad }))
            .await["error"]["code"],
        ERR_INVALID_TOKEN
    );

    // Lead enviando para "lead" é erro (I3).
    let lead_to_lead = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": lead_tok,
                "to": "lead",
                "kind": "info",
                "body": "oi",
            }),
        )
        .await;
    assert!(lead_to_lead.get("error").is_some());

    // Envio para "human" funciona.
    let to_human = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": worker_tok,
                "to": "human",
                "kind": "info",
                "body": "aviso",
            }),
        )
        .await;
    assert!(to_human.get("error").is_none(), "erro: {to_human:?}");

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn events_wait_wakes_on_correlated_reply_and_respects_timeout_cap() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake.sh");
    write_fake_harness(&script);
    write_test_toml(
        workdir,
        &script,
        "[mcp]\nwait_for_events_timeout_seconds = 1\n",
    );

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let mut waiter_rpc = RpcClient::connect(daemon.socket_path()).await;

    let lead_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "lead-w",
        SessionRole::Lead,
        &data_dir.path().join("lead.tok"),
    )
    .await;
    let worker_tok = spawn_fake_session(
        &mut rpc,
        workdir,
        "worker-w",
        SessionRole::Worker,
        &out_tmp.path().join("worker.tok"),
    )
    .await;

    let ask_res: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": worker_tok,
                "to": "lead-w",
                "kind": "question",
                "body": "Qual branch?",
                "expects_reply": true,
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();

    // Worker bloqueia em events.wait aguardando especificamente ask_res.message_id.
    let worker_tok_clone = worker_tok.clone();
    let wait_task = tokio::spawn(async move {
        waiter_rpc
            .call(
                METHOD_EVENTS_WAIT,
                serde_json::json!({
                    "token": worker_tok_clone,
                    "correlation_id": ask_res.message_id,
                    "timeout_ms": 60_000,
                }),
            )
            .await
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    // Lead envia primeiro uma mensagem não relacionada (sem correlation_id): não deve acordar o wait filtrado.
    rpc.call(
        METHOD_MSG_SEND,
        serde_json::json!({
            "token": lead_tok,
            "to": "worker-w",
            "kind": "info",
            "body": "aviso paralelo",
        }),
    )
    .await;

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !wait_task.is_finished(),
        "events.wait filtrado não deveria acordar com mensagem não correlacionada"
    );

    // Lead responde à pergunta -> events.wait deve acordar imediatamente.
    let start = Instant::now();
    let reply_res: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_REPLY,
            serde_json::json!({
                "token": lead_tok,
                "message_id": ask_res.message_id,
                "body": "branch main",
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();

    let wait_resp = tokio::time::timeout(Duration::from_secs(2), wait_task)
        .await
        .expect("events.wait não acordou após reply")
        .unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(800),
        "demorou {:?}",
        start.elapsed()
    );
    let wait_res: InboxReadResult = serde_json::from_value(wait_resp["result"].clone()).unwrap();
    assert!(!wait_res.timed_out);
    assert_eq!(wait_res.items.len(), 1);
    assert_eq!(wait_res.items[0].message_id, reply_res.message_id);
    // A mensagem paralela continua não lida (carona = 1).
    assert_eq!(wait_res.unread, 1);

    // Worker lê o aviso paralelo que ficou preservado no inbox.
    let read_rest: InboxReadResult = serde_json::from_value(
        rpc.call(
            METHOD_INBOX_READ,
            serde_json::json!({ "token": worker_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(read_rest.items.len(), 1);
    assert_eq!(read_rest.items[0].body, "aviso paralelo");
    assert_eq!(read_rest.unread, 0);

    // Agora testamos que timeout_ms alto (30s) é limitado a wait_for_events_timeout_seconds (1s).
    let timeout_start = Instant::now();
    let timed_out_resp = rpc
        .call(
            METHOD_EVENTS_WAIT,
            serde_json::json!({
                "token": worker_tok,
                "timeout_ms": 30_000,
            }),
        )
        .await;
    let elapsed = timeout_start.elapsed();
    let timed_out: InboxReadResult =
        serde_json::from_value(timed_out_resp["result"].clone()).unwrap();
    assert!(timed_out.timed_out);
    assert!(timed_out.items.is_empty());
    assert!(timed_out.intervention.is_none());
    for expected in [false, true] {
        let response = rpc
            .call(
                METHOD_EVENTS_WAIT,
                serde_json::json!({"token":worker_tok,"timeout_ms":1}),
            )
            .await;
        let result: InboxReadResult = serde_json::from_value(response["result"].clone()).unwrap();
        assert_eq!(result.intervention.is_some(), expected);
    }
    assert!(
        elapsed >= Duration::from_millis(850) && elapsed < Duration::from_secs(3),
        "esperava limite de ~1s, levou {elapsed:?}"
    );

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn guardrails_block_excess_causal_depth_and_message_rate_with_events() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake.sh");
    write_fake_harness(&script);
    write_test_toml(
        workdir,
        &script,
        "[guardrails]\nmax_causal_depth = 2\nmax_messages_per_minute = 3\n",
    );

    let base_time = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();
    let clock = Arc::new(ManualClock::new(base_time));
    let bus: Arc<dyn EventBus> = Arc::new(
        SqliteBus::open_with_clock(data_dir.path().join("octryx.db"), clock.clone()).unwrap(),
    );

    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        clock.clone(),
    )
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let tok_a = spawn_fake_session(
        &mut rpc,
        workdir,
        "sess-ga",
        SessionRole::Lead,
        &data_dir.path().join("a.tok"),
    )
    .await;
    let tok_b = spawn_fake_session(
        &mut rpc,
        workdir,
        "sess-gb",
        SessionRole::Worker,
        &out_tmp.path().join("b.tok"),
    )
    .await;

    // 1. Profundidade causal: depth 0 -> 1 -> 2 ok; depth 3 (> 2) -> ERR_GUARDRAIL.
    let m0: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": tok_a,
                "to": "sess-gb",
                "kind": "question",
                "body": "d0",
                "expects_reply": true,
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    let m1: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_REPLY,
            serde_json::json!({
                "token": tok_b,
                "message_id": m0.message_id,
                "body": "d1",
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    let m2: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_REPLY,
            serde_json::json!({
                "token": tok_a,
                "message_id": m1.message_id,
                "body": "d2",
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    let depth_err = rpc
        .call(
            METHOD_MSG_REPLY,
            serde_json::json!({
                "token": tok_b,
                "message_id": m2.message_id,
                "body": "d3",
            }),
        )
        .await;
    assert_eq!(depth_err["error"]["code"], ERR_GUARDRAIL);

    let guard_b = daemon
        .bus()
        .list(
            &SubjectFilter::parse("agents.sess-gb.guardrail").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(guard_b.len(), 1);
    assert!(
        guard_b[0].event.payload["reason"]
            .as_str()
            .unwrap()
            .contains("max_causal_depth")
    );

    // 2. Taxa por minuto: sess-ga já mandou 2 mensagens (m0, m2); pode mandar mais 1 (total 3),
    //    a 4ª no mesmo minuto dispara ERR_GUARDRAIL.
    let m_ok = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": tok_a,
                "to": "sess-gb",
                "kind": "info",
                "body": "3a msg",
            }),
        )
        .await;
    assert!(m_ok.get("error").is_none());

    let rate_err = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": tok_a,
                "to": "sess-gb",
                "kind": "info",
                "body": "4a msg",
            }),
        )
        .await;
    assert_eq!(rate_err["error"]["code"], ERR_GUARDRAIL);

    let guard_a = daemon
        .bus()
        .list(
            &SubjectFilter::parse("agents.sess-ga.guardrail").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(guard_a.len(), 1);
    assert!(
        guard_a[0].event.payload["reason"]
            .as_str()
            .unwrap()
            .contains("max_messages_per_minute")
    );

    // Após 60s, a janela desliza e sess-ga volta a poder enviar.
    clock.advance_ms(60_000);
    let after_min = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": tok_a,
                "to": "sess-gb",
                "kind": "info",
                "body": "apos 1 min",
            }),
        )
        .await;
    assert!(after_min.get("error").is_none());

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn unacked_message_returns_to_inbox_after_ack_wait() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let script = workdir.join("fake.sh");
    write_fake_harness(&script);
    write_test_toml(workdir, &script, "");

    let base_time = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();
    let clock = Arc::new(ManualClock::new(base_time));
    let bus: Arc<dyn EventBus> = Arc::new(
        SqliteBus::open_with_clock(data_dir.path().join("octryx.db"), clock.clone()).unwrap(),
    );

    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        clock.clone(),
    )
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let tok_a = spawn_fake_session(
        &mut rpc,
        workdir,
        "sess-aa",
        SessionRole::Lead,
        &data_dir.path().join("a.tok"),
    )
    .await;
    let tok_b = spawn_fake_session(
        &mut rpc,
        workdir,
        "sess-ab",
        SessionRole::Worker,
        &out_tmp.path().join("b.tok"),
    )
    .await;

    let sent: MsgSendResult = serde_json::from_value(
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": tok_a,
                "to": "sess-ab",
                "kind": "info",
                "body": "precisa de ack",
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();

    // Primeira leitura entrega, mas sem ack.
    let first: InboxReadResult = serde_json::from_value(
        rpc.call(METHOD_INBOX_READ, serde_json::json!({ "token": tok_b }))
            .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].message_id, sent.message_id);
    assert_eq!(first.unread, 0);

    // Antes do ack_wait (30s): inbox está vazio.
    clock.advance_ms(29_000);
    let mid: InboxReadResult = serde_json::from_value(
        rpc.call(METHOD_INBOX_READ, serde_json::json!({ "token": tok_b }))
            .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(mid.items.is_empty());

    // Depois do ack_wait: mensagem volta a aparecer no inbox.
    clock.advance_ms(1_000);
    let redelivered: InboxReadResult = serde_json::from_value(
        rpc.call(METHOD_INBOX_READ, serde_json::json!({ "token": tok_b }))
            .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(redelivered.items.len(), 1);
    assert_eq!(redelivered.items[0].message_id, sent.message_id);

    // Agora confirma com inbox.ack -> não volta mais mesmo após outro minuto.
    let ack = rpc
        .call(
            METHOD_INBOX_ACK,
            serde_json::json!({
                "token": tok_b,
                "message_ids": [sent.message_id],
            }),
        )
        .await;
    assert!(ack.get("error").is_none());
    let again = rpc
        .call(
            METHOD_INBOX_ACK,
            serde_json::json!({
                "token":tok_b,"message_ids":[sent.message_id]
            }),
        )
        .await;
    assert_eq!(again["result"]["acked"], 0);
    assert_eq!(again["result"]["already_acked"], 1);
    let foreign = rpc
        .call(
            METHOD_INBOX_ACK,
            serde_json::json!({
                "token":tok_a,"message_ids":[sent.message_id]
            }),
        )
        .await;
    assert!(foreign.get("error").is_some());
    let traffic = daemon
        .sessions()
        .metrics(&octryx_core::SessionId::new("sess-ab").unwrap())
        .await
        .unwrap()
        .traffic;
    assert_eq!((traffic.distinct_bodies, traffic.repeated_bodies), (1, 1));
    assert_eq!(traffic.channels["read"].retries, 1);

    clock.advance_ms(60_000);
    let after_ack: InboxReadResult = serde_json::from_value(
        rpc.call(METHOD_INBOX_READ, serde_json::json!({ "token": tok_b }))
            .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(after_ack.items.is_empty());

    daemon.shutdown().await.unwrap();
}

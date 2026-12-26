use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use octryx_bus::{EventBus, SqliteBus, SystemClock};
use octryx_core::api::{
    AgentSpawnResult, CheckpointManifest, InboxReadResult, METHOD_AGENT_SPAWN, METHOD_EVENTS_WAIT,
    METHOD_HOOK_REPORT, METHOD_INBOX_ACK, METHOD_INBOX_READ, METHOD_MSG_SEND, METHOD_RUN_END,
    METHOD_RUN_LIST, METHOD_RUN_PAUSE, METHOD_RUN_RESUME, METHOD_SESSION_GET, METHOD_SESSION_SPAWN,
    ManifestSession, PauseReason, RunInfo, RunResumeResult, RunStatus, SessionInfo,
    SessionSpawnResult,
};
use octryx_core::{
    EventBuilder, EventId, Participant, RunId, SessionId, SessionRole, SessionState, Subject,
    SubjectFilter,
};
use octryxd::runs::{RunEndedPayload, RunResumedPayload, RunStartedPayload};
use octryxd::{DaemonConfig, SessionService, start_daemon};
use rusqlite::{Connection, params};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;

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

async fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .await
        .expect("falha ao executar git");
    assert!(
        out.status.success(),
        "git {:?} falhou em {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

async fn init_git_repo_with_commit(dir: &Path, toml_contents: &str) {
    git_in(dir, &["init", "--quiet", "-b", "main"]).await;
    git_in(dir, &["config", "user.name", "Octryx Test"]).await;
    git_in(dir, &["config", "user.email", "octryx@example.com"]).await;
    fs::write(dir.join("README.md"), "repo example\n").unwrap();
    fs::write(dir.join("octryx.toml"), toml_contents).unwrap();
    git_in(dir, &["add", "README.md", "octryx.toml"]).await;
    git_in(dir, &["commit", "--quiet", "-m", "initial"]).await;
}

async fn wait_for_file(path: &Path) -> String {
    for _ in 0..250 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi gravado a tempo", path.display());
}

fn write_fake_agent_script(path: &Path, role_env_prefix: &str) {
    let body = format!(
        r##"#!/usr/bin/env python3
import json, os, socket, sys

tok = os.environ.get("OCTRYX_SESSION_TOKEN", "")
data_dir = os.environ.get("OCTRYX_DATA_DIR", "")
tok_out = os.environ.get("{prefix}_TOK_OUT", "")
if tok_out:
    with open(tok_out, "w") as f:
        f.write(tok)

def rpc_call(method, params):
    sock_path = os.path.join(data_dir, "octryxd.sock")
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock_path)
    req = json.dumps({{"jsonrpc": "2.0", "id": 1, "method": method, "params": params}}) + "\n"
    s.sendall(req.encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk
    s.close()
    return json.loads(buf.decode("utf-8"))

sys.stdout.write("Ready\n")
sys.stdout.flush()

handoff_done = False

while True:
    line = sys.stdin.readline()
    if not line:
        break
    if os.environ.get("{prefix}_AUTO_HANDOFF") == "1" and not handoff_done and "[octryx]" in line and "Use read_inbox" in line:
        inbox = rpc_call("inbox.read", {{"token": tok, "max": 10}})
        items = inbox.get("result", {{}}).get("items", [])
        for item in items:
            if "handoff" in item.get("body", "").lower():
                rpc_call("inbox.ack", {{"token": tok, "message_ids": [item["message_id"]]}})
                os.makedirs(".octryx", exist_ok=True)
                with open(".octryx/handoff.md", "w") as hf:
                    hf.write("# Handoff {prefix}\nTrabalho salvo.\n")
                rpc_call("agent.handoff_done", {{"token": tok, "path": ".octryx/handoff.md"}})
                handoff_done = True
                break
"##,
        prefix = role_env_prefix
    );
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn inbox_name(sid: &SessionId) -> String {
    format!("inbox-{sid}")
}

fn consumer_counts(db_path: &Path, consumer: &str) -> (i64, i64, i64) {
    let conn = Connection::open(db_path).unwrap();
    let c: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM consumers WHERE name = ?1",
            params![consumer],
            |r| r.get(0),
        )
        .unwrap();
    let p: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pending WHERE consumer = ?1",
            params![consumer],
            |r| r.get(0),
        )
        .unwrap();
    let d: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM inbox_deferred WHERE consumer = ?1",
            params![consumer],
            |r| r.get(0),
        )
        .unwrap();
    (c, p, d)
}

fn events_count(db_path: &Path) -> i64 {
    let conn = Connection::open(db_path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

fn sample_toml(lead_script: &Path, worker_script: &Path) -> String {
    format!(
        r#"[notify]
command = []

[pause]
grace_seconds = 1
keep_checkpoints = false

[agents.lead]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_AUTO_HANDOFF", "WORKER_TOK_OUT", "WORKER_AUTO_HANDOFF"]

[agents.worker]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_AUTO_HANDOFF"]
"#,
        lead_script.display(),
        worker_script.display()
    )
}

async fn spawn_lead_and_worker(
    rpc: &mut RpcClient,
    workdir: &Path,
    token_dir: &Path,
    auto_handoff: bool,
) -> (SessionId, String, RunId, SessionId, String) {
    let lead_tok_file = token_dir.join("lead.tok");
    let worker_tok_file = token_dir.join("worker.tok");
    let path_env = std::env::var("PATH").unwrap_or_default();
    let mut env_map = BTreeMap::new();
    env_map.insert("PATH".to_string(), path_env);
    env_map.insert(
        "LEAD_TOK_OUT".to_string(),
        lead_tok_file.display().to_string(),
    );
    env_map.insert(
        "WORKER_TOK_OUT".to_string(),
        worker_tok_file.display().to_string(),
    );
    if auto_handoff {
        env_map.insert("LEAD_AUTO_HANDOFF".to_string(), "1".to_string());
        env_map.insert("WORKER_AUTO_HANDOFF".to_string(), "1".to_string());
    }

    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead",
                "role": "lead",
                "workdir": workdir,
                "env": env_map,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(
        spawn_lead.get("error").is_none(),
        "spawn lead falhou: {spawn_lead:?}"
    );
    let lead_res: SessionSpawnResult =
        serde_json::from_value(spawn_lead["result"].clone()).unwrap();
    let lead_sid = lead_res.session_id;
    let lead_tok = wait_for_file(&lead_tok_file).await;

    let run_list = rpc.call(METHOD_RUN_LIST, serde_json::json!({})).await;
    assert!(
        run_list.get("error").is_none(),
        "run.list falhou: {run_list:?}"
    );
    let runs: Vec<RunInfo> = serde_json::from_value(run_list["result"].clone()).unwrap();
    let run_id = runs
        .into_iter()
        .find(|r| r.lead_session_id == lead_sid)
        .expect("lead deve abrir run")
        .run_id;

    let spawn_worker = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "worker",
            }),
        )
        .await;
    assert!(
        spawn_worker.get("error").is_none(),
        "spawn worker falhou: {spawn_worker:?}"
    );
    let worker_res: AgentSpawnResult =
        serde_json::from_value(spawn_worker["result"].clone()).unwrap();
    let worker_tok = wait_for_file(&worker_tok_file).await;

    (
        lead_sid,
        lead_tok,
        run_id,
        worker_res.session_id,
        worker_tok,
    )
}

async fn wait_session_exited(rpc: &mut RpcClient, sid: &SessionId) -> SessionInfo {
    for _ in 0..200 {
        let resp = rpc
            .call(METHOD_SESSION_GET, serde_json::json!({ "session_id": sid }))
            .await;
        if let Ok(info) = serde_json::from_value::<SessionInfo>(resp["result"].clone())
            && info.ended_at.is_some()
        {
            return info;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("sessão {sid} não encerrou a tempo");
}

async fn seed_ended_and_paused_runs(
    bus: &SqliteBus,
    db_path: &Path,
) -> (Vec<SessionId>, Vec<SessionId>) {
    let now = Utc::now();
    let wd_ended = PathBuf::from("/tmp/example-ended");
    let wd_paused = PathBuf::from("/tmp/example-paused");

    let run_ended = RunId::new("run-ended-leftovers").unwrap();
    let e_lead1 = SessionId::new("sess-e-lead-1").unwrap();
    let e_worker1 = SessionId::new("sess-e-worker-1").unwrap();
    let e_worker_rep = SessionId::new("sess-e-worker-rep").unwrap();
    let e_lead2 = SessionId::new("sess-e-lead-2").unwrap();
    let e_worker2 = SessionId::new("sess-e-worker-2").unwrap();

    let run_paused = RunId::new("run-paused-keep").unwrap();
    let p_lead1 = SessionId::new("sess-p-lead-1").unwrap();
    let p_worker1 = SessionId::new("sess-p-worker-1").unwrap();

    let publish_run = |rid: RunId, name: &'static str, ts, payload: Value| {
        let subject = Subject::run(&rid, name).unwrap();
        let ev = EventBuilder::new(subject, name)
            .run_id(rid)
            .payload(payload)
            .build_with_source(Participant::Core, EventId::new(), ts);
        bus.publish(ev)
    };

    publish_run(
        run_ended.clone(),
        "started",
        now,
        serde_json::to_value(RunStartedPayload {
            run_id: run_ended.clone(),
            lead_session_id: e_lead1.clone(),
            profile: "lead".to_string(),
            workdir: wd_ended.clone(),
            managed_worktree: false,
            lead_no_sandbox: false,
        })
        .unwrap(),
    )
    .await
    .unwrap();

    let mut replaces = BTreeMap::new();
    replaces.insert(e_lead1.clone(), e_lead2.clone());
    replaces.insert(e_worker1.clone(), e_worker2.clone());
    replaces.insert(e_worker_rep.clone(), e_worker2.clone());
    publish_run(
        run_ended.clone(),
        "resumed",
        now + ChronoDuration::seconds(5),
        serde_json::to_value(RunResumedPayload {
            run_id: run_ended.clone(),
            lead_session_id: e_lead2.clone(),
            lead_profile: "lead".to_string(),
            sessions: vec![e_lead2.clone(), e_worker2.clone()],
            divergences: Vec::new(),
            replaces,
        })
        .unwrap(),
    )
    .await
    .unwrap();

    publish_run(
        run_ended.clone(),
        "ended",
        now + ChronoDuration::seconds(10),
        serde_json::to_value(RunEndedPayload {
            run_id: run_ended,
            keep_checkpoints: false,
            summary: serde_json::json!({}),
        })
        .unwrap(),
    )
    .await
    .unwrap();

    publish_run(
        run_paused.clone(),
        "started",
        now,
        serde_json::to_value(RunStartedPayload {
            run_id: run_paused.clone(),
            lead_session_id: p_lead1.clone(),
            profile: "lead".to_string(),
            workdir: wd_paused.clone(),
            managed_worktree: false,
            lead_no_sandbox: false,
        })
        .unwrap(),
    )
    .await
    .unwrap();

    let manifest = CheckpointManifest {
        run_id: run_paused.clone(),
        paused_at: now + ChronoDuration::seconds(5),
        reason: PauseReason::UserPause,
        clean: true,
        lead: ManifestSession {
            function: None,
            session_id: p_lead1.clone(),
            profile: "lead".to_string(),
            role: SessionRole::Lead,
            task_id: None,
            round: None,
            workdir: wd_paused.clone(),
            checkpoint_ref: None,
            native_session_id: None,
            handoff: None,
            last_state: SessionState::Idle,
        },
        sessions: vec![ManifestSession {
            function: None,
            session_id: p_worker1.clone(),
            profile: "worker".to_string(),
            role: SessionRole::Worker,
            task_id: None,
            round: None,
            workdir: wd_paused,
            checkpoint_ref: None,
            native_session_id: None,
            handoff: None,
            last_state: SessionState::Idle,
        }],
        pending_inbox: BTreeMap::new(),
        elapsed_minutes: BTreeMap::new(),
    };
    publish_run(
        run_paused,
        "paused",
        now + ChronoDuration::seconds(5),
        serde_json::to_value(manifest).unwrap(),
    )
    .await
    .unwrap();

    let ended_sessions = vec![e_lead1, e_worker1, e_worker_rep, e_lead2, e_worker2];
    let paused_sessions = vec![p_lead1, p_worker1];

    let corr_id = EventId::new();
    for sid in ended_sessions.iter().chain(paused_sessions.iter()) {
        let cname = inbox_name(sid);
        let subj = Subject::parse(&format!("msgs.{sid}")).unwrap();
        let filter = SubjectFilter::parse(&format!("msgs.{sid}")).unwrap();
        bus.ensure_consumer(&cname, filter, Duration::from_secs(60), 5)
            .await
            .unwrap();

        let deferred_ev = EventBuilder::new(subj.clone(), "message")
            .payload(serde_json::json!({ "body": "adiada example" }))
            .build_with_source(Participant::Human, EventId::new(), now);
        let pending_ev = EventBuilder::new(subj, "message")
            .correlation_id(corr_id)
            .payload(serde_json::json!({ "body": "pendente example" }))
            .build_with_source(Participant::Human, EventId::new(), now);
        bus.publish(deferred_ev).await.unwrap();
        bus.publish(pending_ev).await.unwrap();
        assert_eq!(
            bus.fetch_correlated(&cname, Some(corr_id), 10, Duration::ZERO)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(consumer_counts(db_path, &cname), (1, 1, 1));
    }

    (ended_sessions, paused_sessions)
}

#[tokio::test]
async fn cleanup_ended_run_consumers_handles_reconstructed_replaced_sessions() {
    let data_dir = TempDir::new().unwrap();
    let db_path = data_dir.path().join("octryx.db");
    let bus = Arc::new(SqliteBus::open(&db_path).unwrap());
    let (ended_sessions, paused_sessions) = seed_ended_and_paused_runs(&bus, &db_path).await;
    let events_before = events_count(&db_path);

    let sessions = SessionService::new(bus, Arc::new(SystemClock), data_dir.path().to_path_buf());
    let removed = sessions.cleanup_ended_run_consumers().await.unwrap();
    assert_eq!(removed, ended_sessions.len());

    for sid in &ended_sessions {
        assert_eq!(
            consumer_counts(&db_path, &inbox_name(sid)),
            (0, 0, 0),
            "consumidor de run encerrada deveria ser removido: {sid}"
        );
    }
    for sid in &paused_sessions {
        assert_eq!(
            consumer_counts(&db_path, &inbox_name(sid)),
            (1, 1, 1),
            "consumidor de run pausada deve permanecer intacto: {sid}"
        );
    }
    assert_eq!(events_count(&db_path), events_before);
}

#[tokio::test]
async fn restart_cleans_ended_run_leftovers_and_preserves_paused_run() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let db_path = data_dir.path().join("octryx.db");
        let (ended_sessions, paused_sessions, events_before) = {
            let bus = SqliteBus::open(&db_path).unwrap();
            let (ended, paused) = seed_ended_and_paused_runs(&bus, &db_path).await;
            let count = events_count(&db_path);
            (ended, paused, count)
        };

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();

        for sid in &ended_sessions {
            assert_eq!(
                consumer_counts(&db_path, &inbox_name(sid)),
                (0, 0, 0),
                "restos da run encerrada devem ser limpos no boot: {sid}"
            );
        }
        for sid in &paused_sessions {
            assert_eq!(
                consumer_counts(&db_path, &inbox_name(sid)),
                (1, 1, 1),
                "restos da run pausada devem ser mantidos no boot: {sid}"
            );
        }
        assert_eq!(events_count(&db_path), events_before);

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout no teste de reinício");
}

#[tokio::test]
async fn ending_active_run_removes_consumers_keeps_events_and_rejects_late_calls() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();
        let token_dir = TempDir::new().unwrap();
        let db_path = data_dir.path().join("octryx.db");

        let lead_script = token_dir.path().join("lead.py");
        let worker_script = token_dir.path().join("worker.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");
        init_git_repo_with_commit(repo_dir.path(), &sample_toml(&lead_script, &worker_script))
            .await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let (lead_sid, lead_tok, run_id, worker_sid, worker_tok) =
            spawn_lead_and_worker(&mut rpc, repo_dir.path(), token_dir.path(), false).await;

        // Envia mensagem para o worker e lê sem ack (fica em pending), além de gerar inbox_deferred.
        let send_resp = rpc
            .call(
                METHOD_MSG_SEND,
                serde_json::json!({
                    "token": lead_tok,
                    "to": worker_sid,
                    "kind": "info",
                    "body": "mensagem pendente example",
                }),
            )
            .await;
        assert!(send_resp.get("error").is_none(), "{send_resp:?}");
        let msg_id = send_resp["result"]["message_id"]
            .as_str()
            .unwrap()
            .to_string();

        let read_resp = rpc
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": worker_tok, "max": 10 }),
            )
            .await;
        let read: InboxReadResult = serde_json::from_value(read_resp["result"].clone()).unwrap();
        assert!(!read.items.is_empty());

        let send_def = rpc
            .call(
                METHOD_MSG_SEND,
                serde_json::json!({
                    "token": lead_tok,
                    "to": worker_sid,
                    "kind": "info",
                    "body": "mensagem adiada example",
                }),
            )
            .await;
        assert!(send_def.get("error").is_none(), "{send_def:?}");
        let _ = rpc
            .call(
                METHOD_EVENTS_WAIT,
                serde_json::json!({
                    "token": worker_tok,
                    "correlation_id": EventId::new(),
                    "timeout_ms": 50,
                }),
            )
            .await;

        assert_eq!(consumer_counts(&db_path, &inbox_name(&worker_sid)).0, 1);
        assert!(consumer_counts(&db_path, &inbox_name(&worker_sid)).1 >= 1);
        assert!(consumer_counts(&db_path, &inbox_name(&worker_sid)).2 >= 1);
        let events_before = events_count(&db_path);

        let end_resp = rpc
            .call(METHOD_RUN_END, serde_json::json!({ "run_id": run_id }))
            .await;
        assert!(end_resp.get("error").is_none(), "{end_resp:?}");
        assert_eq!(
            serde_json::from_value::<RunStatus>(end_resp["result"]["status"].clone()).unwrap(),
            RunStatus::Ended
        );
        assert_eq!(end_resp["result"]["summary"]["run_id"], run_id.as_str());

        assert_eq!(consumer_counts(&db_path, &inbox_name(&lead_sid)), (0, 0, 0));
        assert_eq!(
            consumer_counts(&db_path, &inbox_name(&worker_sid)),
            (0, 0, 0)
        );
        assert!(events_count(&db_path) >= events_before);

        // Chamadas tardias não derrubam o daemon nem recriam consumidores.
        let late_hook = rpc
            .call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": worker_tok,
                    "harness": "claude-code",
                    "event": "Stop",
                    "payload": {},
                }),
            )
            .await;
        assert!(late_hook.get("error").is_some());
        let late_read = rpc
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": worker_tok, "max": 5 }),
            )
            .await;
        assert!(late_read.get("error").is_some());
        let late_ack = rpc
            .call(
                METHOD_INBOX_ACK,
                serde_json::json!({ "token": worker_tok, "message_ids": [msg_id] }),
            )
            .await;
        assert!(late_ack.get("error").is_some());
        let late_wait = rpc
            .call(
                METHOD_EVENTS_WAIT,
                serde_json::json!({ "token": worker_tok, "timeout_ms": 20 }),
            )
            .await;
        assert!(late_wait.get("error").is_some());

        assert_eq!(
            consumer_counts(&db_path, &inbox_name(&worker_sid)),
            (0, 0, 0)
        );
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout no teste de encerrar run ativa");
}

#[tokio::test]
async fn ending_paused_run_removes_consumers_and_keeps_events() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();
        let token_dir = TempDir::new().unwrap();
        let db_path = data_dir.path().join("octryx.db");

        let lead_script = token_dir.path().join("lead.py");
        let worker_script = token_dir.path().join("worker.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");
        init_git_repo_with_commit(repo_dir.path(), &sample_toml(&lead_script, &worker_script))
            .await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let (lead_sid, lead_tok, run_id, worker_sid, worker_tok) =
            spawn_lead_and_worker(&mut rpc, repo_dir.path(), token_dir.path(), true).await;

        let send_resp = rpc
            .call(
                METHOD_MSG_SEND,
                serde_json::json!({
                    "token": lead_tok,
                    "to": worker_sid,
                    "kind": "info",
                    "body": "pendente na pausa example",
                }),
            )
            .await;
        assert!(send_resp.get("error").is_none(), "{send_resp:?}");
        let _ = rpc
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": worker_tok, "max": 10 }),
            )
            .await;

        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": run_id, "reason": "user_pause" }),
            )
            .await;
        assert!(pause_resp.get("error").is_none(), "{pause_resp:?}");

        assert_eq!(consumer_counts(&db_path, &inbox_name(&lead_sid)).0, 1);
        assert_eq!(consumer_counts(&db_path, &inbox_name(&worker_sid)).0, 1);
        assert!(consumer_counts(&db_path, &inbox_name(&worker_sid)).1 >= 1);
        let events_before = events_count(&db_path);

        let end_resp = rpc
            .call(METHOD_RUN_END, serde_json::json!({ "run_id": run_id }))
            .await;
        assert!(end_resp.get("error").is_none(), "{end_resp:?}");
        assert_eq!(consumer_counts(&db_path, &inbox_name(&lead_sid)), (0, 0, 0));
        assert_eq!(
            consumer_counts(&db_path, &inbox_name(&worker_sid)),
            (0, 0, 0)
        );
        assert!(events_count(&db_path) >= events_before);

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout no teste de encerrar run pausada");
}

#[tokio::test]
async fn ending_run_by_lead_token_removes_deferred_lead_consumer_after_kill() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();
        let token_dir = TempDir::new().unwrap();
        let db_path = data_dir.path().join("octryx.db");

        let lead_script = token_dir.path().join("lead.py");
        let worker_script = token_dir.path().join("worker.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");
        init_git_repo_with_commit(repo_dir.path(), &sample_toml(&lead_script, &worker_script))
            .await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let (lead_sid, lead_tok, run_id, worker_sid, worker_tok) =
            spawn_lead_and_worker(&mut rpc, repo_dir.path(), token_dir.path(), false).await;

        let send_to_lead = rpc
            .call(
                METHOD_MSG_SEND,
                serde_json::json!({
                    "token": worker_tok,
                    "to": "lead",
                    "kind": "info",
                    "body": "aviso para o lead example",
                }),
            )
            .await;
        assert!(send_to_lead.get("error").is_none(), "{send_to_lead:?}");
        let _ = rpc
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": lead_tok, "max": 10 }),
            )
            .await;
        assert!(consumer_counts(&db_path, &inbox_name(&lead_sid)).1 >= 1);
        let events_before = events_count(&db_path);

        let end_resp = rpc
            .call(METHOD_RUN_END, serde_json::json!({ "token": lead_tok }))
            .await;
        assert!(end_resp.get("error").is_none(), "{end_resp:?}");
        assert_eq!(end_resp["result"]["summary"]["run_id"], run_id.as_str());

        // Worker já teve o consumidor removido imediatamente.
        assert_eq!(
            consumer_counts(&db_path, &inbox_name(&worker_sid)),
            (0, 0, 0)
        );

        let lead_after = wait_session_exited(&mut rpc, &lead_sid).await;
        assert_eq!(lead_after.end_reason.as_deref(), Some("ended"));

        let mut cleaned = false;
        for _ in 0..100 {
            if consumer_counts(&db_path, &inbox_name(&lead_sid)) == (0, 0, 0) {
                cleaned = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(
            cleaned,
            "consumidor do lead deve ser removido após o kill adiado"
        );
        assert!(events_count(&db_path) >= events_before);

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout no teste de encerrar run pelo lead");
}

#[tokio::test]
async fn pause_and_resume_redelivers_pending_and_end_removes_replaced_consumers() {
    tokio::time::timeout(Duration::from_secs(40), async {
        let data_dir = TempDir::new().unwrap();
        let repo_dir = TempDir::new().unwrap();
        let token_dir = TempDir::new().unwrap();
        let db_path = data_dir.path().join("octryx.db");

        let lead_script = token_dir.path().join("lead.py");
        let worker_script = token_dir.path().join("worker.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");
        init_git_repo_with_commit(repo_dir.path(), &sample_toml(&lead_script, &worker_script))
            .await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let (old_lead_sid, old_lead_tok, run_id, old_worker_sid, old_worker_tok) =
            spawn_lead_and_worker(&mut rpc, repo_dir.path(), token_dir.path(), true).await;

        let send_resp = rpc
            .call(
                METHOD_MSG_SEND,
                serde_json::json!({
                    "token": old_lead_tok,
                    "to": old_worker_sid,
                    "kind": "info",
                    "body": "sobrevive-a-pausa-example",
                }),
            )
            .await;
        assert!(send_resp.get("error").is_none(), "{send_resp:?}");
        let _ = rpc
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": old_worker_tok, "max": 10 }),
            )
            .await;
        assert!(consumer_counts(&db_path, &inbox_name(&old_worker_sid)).1 >= 1);

        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": run_id, "reason": "user_pause" }),
            )
            .await;
        assert!(pause_resp.get("error").is_none(), "{pause_resp:?}");
        assert_eq!(consumer_counts(&db_path, &inbox_name(&old_worker_sid)).0, 1);
        assert!(consumer_counts(&db_path, &inbox_name(&old_worker_sid)).1 >= 1);

        let lead_tok_file = token_dir.path().join("lead.tok");
        let worker_tok_file = token_dir.path().join("worker.tok");
        fs::write(&lead_tok_file, "").unwrap();
        fs::write(&worker_tok_file, "").unwrap();
        let mut resume_env = BTreeMap::new();
        resume_env.insert(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        );
        resume_env.insert(
            "LEAD_TOK_OUT".to_string(),
            lead_tok_file.display().to_string(),
        );
        resume_env.insert(
            "WORKER_TOK_OUT".to_string(),
            worker_tok_file.display().to_string(),
        );

        let resume_resp = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": run_id,
                    "env": resume_env,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(resume_resp.get("error").is_none(), "{resume_resp:?}");
        let resumed: RunResumeResult =
            serde_json::from_value(resume_resp["result"].clone()).unwrap();
        let new_lead_sid = resumed.lead_session_id;
        let new_worker_sid = resumed
            .sessions
            .into_iter()
            .find(|s| s != &new_lead_sid)
            .expect("novo worker deve existir após retomada");
        let new_worker_tok = wait_for_file(&worker_tok_file).await;
        assert_ne!(new_worker_tok, old_worker_tok);

        let read_after = rpc
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": new_worker_tok, "max": 10 }),
            )
            .await;
        let items = serde_json::from_value::<InboxReadResult>(read_after["result"].clone())
            .unwrap()
            .items;
        assert!(
            items
                .iter()
                .any(|i| i.body.contains("sobrevive-a-pausa-example")),
            "mensagem pendente deveria ser reentregue após retomada: {items:?}"
        );

        let events_before = events_count(&db_path);
        let end_resp = rpc
            .call(METHOD_RUN_END, serde_json::json!({ "run_id": run_id }))
            .await;
        assert!(end_resp.get("error").is_none(), "{end_resp:?}");

        for sid in [old_lead_sid, old_worker_sid, new_lead_sid, new_worker_sid] {
            assert_eq!(
                consumer_counts(&db_path, &inbox_name(&sid)),
                (0, 0, 0),
                "consumidor (inclusive substituído) deve ser removido no end: {sid}"
            );
        }
        assert!(events_count(&db_path) >= events_before);

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout no teste de pausar, retomar e encerrar");
}

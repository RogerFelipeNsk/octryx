use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use octryx_bus::{EventBus, ManualClock, SqliteBus};
use octryx_core::api::{
    AgentSpawnResult, CheckpointManifest, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE,
    METHOD_HOOK_REPORT, METHOD_MSG_SEND, METHOD_RUN_GET, METHOD_RUN_LIST, METHOD_RUN_PAUSE,
    METHOD_SESSION_LIST, METHOD_SESSION_SPAWN, METHOD_TASK_SIGNAL, PauseReason, RunInfo, RunStatus,
};
use octryx_core::{SessionState, SubjectFilter, TaskId, TaskStatus};
use octryxd::{DaemonConfig, start_daemon, start_daemon_with_bus};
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
    fs::write(
        dir.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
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

async fn send_claude_hook(rpc: &mut RpcClient, token: &str, event: &str, payload: Value) {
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

async fn wait_run_paused(rpc: &mut RpcClient, run_id: &str) -> RunInfo {
    for _ in 0..250 {
        let resp = rpc
            .call(METHOD_RUN_GET, serde_json::json!({ "run_id": run_id }))
            .await;
        if let Some(res) = resp.get("result") {
            let info: RunInfo = serde_json::from_value(res.clone()).unwrap();
            if info.status == RunStatus::Paused {
                return info;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("run {run_id} não chegou a PAUSED");
}

async fn wait_pid_dead(pid: u32) {
    for _ in 0..100 {
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .unwrap()
            .success();
        if !alive {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("processo {pid} ficou órfão");
}

fn write_fake_lead_script(path: &Path) {
    fs::write(
        path,
        r##"#!/usr/bin/env python3
import json, os, socket, sys, threading, time

tok = os.environ.get("OCTRYX_SESSION_TOKEN", "")
data_dir = os.environ.get("OCTRYX_DATA_DIR", "")
with open(os.environ["LEAD_TOK_OUT"], "w") as f:
    f.write(tok)

def rpc_call(method, params):
    sock_path = os.path.join(data_dir, "octryxd.sock")
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock_path)
    req = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n"
    s.sendall(req.encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk
    s.close()
    return json.loads(buf.decode("utf-8"))

def watch_exit():
    flag = os.environ.get("LEAD_EXIT_FLAG", "")
    if not flag:
        return
    while True:
        if os.path.exists(flag):
            os._exit(0)
        time.sleep(0.02)

if os.environ.get("LEAD_EXIT_FLAG"):
    threading.Thread(target=watch_exit, daemon=True).start()

sys.stdout.write("Lead ready\n")
sys.stdout.flush()

input_log = os.environ.get("LEAD_INPUT_LOG", "")
handoff_done = False

while True:
    line = sys.stdin.readline()
    if not line:
        break
    if input_log:
        with open(input_log, "a") as f:
            f.write(line)
            f.flush()
    if os.environ.get("LEAD_AUTO_HANDOFF") == "1" and not handoff_done and "[octryx]" in line:
        inbox = rpc_call("inbox.read", {"token": tok, "max": 10})
        items = inbox.get("result", {}).get("items", [])
        for item in items:
            if "handoff" in item.get("body", "").lower():
                rpc_call("inbox.ack", {"token": tok, "message_ids": [item["message_id"]]})
                os.makedirs(".octryx", exist_ok=True)
                with open(".octryx/handoff.md", "w") as hf:
                    hf.write("# Lead Handoff\nPlano e tasks preservados.\n")
                rpc_call("agent.handoff_done", {"token": tok, "path": ".octryx/handoff.md"})
                handoff_done = True
                break
"##,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_fake_worker_script(path: &Path) {
    fs::write(
        path,
        r##"#!/usr/bin/env python3
import json, os, socket, subprocess, sys

tok = os.environ.get("OCTRYX_SESSION_TOKEN", "")
data_dir = os.environ.get("OCTRYX_DATA_DIR", "")
with open(os.environ["WORKER_TOK_OUT"], "w") as f:
    f.write(tok)

if os.environ.get("WORKER_CHILD_PID_OUT"):
    proc = subprocess.Popen(["sleep", "60"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    with open(os.environ["WORKER_CHILD_PID_OUT"], "w") as f:
        f.write(str(proc.pid))

if os.environ.get("WORKER_MAKE_CHANGES") == "1":
    with open("README.md", "a") as f:
        f.write("alteração em andamento\n")
    os.makedirs("src", exist_ok=True)
    with open("src/feature.rs", "w") as f:
        f.write("pub fn nova() -> i32 { 42 }\n")

def rpc_call(method, params):
    sock_path = os.path.join(data_dir, "octryxd.sock")
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock_path)
    req = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}) + "\n"
    s.sendall(req.encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk
    s.close()
    return json.loads(buf.decode("utf-8"))

sys.stdout.write("Worker ready\n")
sys.stdout.flush()

input_log = os.environ.get("WORKER_INPUT_LOG", "")
handoff_done = False

while True:
    line = sys.stdin.readline()
    if not line:
        break
    if input_log:
        with open(input_log, "a") as f:
            f.write(line)
            f.flush()
    if os.environ.get("WORKER_AUTO_HANDOFF") == "1" and not handoff_done and "[octryx]" in line:
        inbox = rpc_call("inbox.read", {"token": tok, "max": 10})
        items = inbox.get("result", {}).get("items", [])
        for item in items:
            if "handoff" in item.get("body", "").lower():
                rpc_call("inbox.ack", {"token": tok, "message_ids": [item["message_id"]]})
                os.makedirs(".octryx", exist_ok=True)
                with open(".octryx/handoff.md", "w") as hf:
                    hf.write("# Worker Handoff\nArquivo novo e modificado prontos.\n")
                rpc_call("agent.handoff_done", {"token": tok, "path": ".octryx/handoff.md"})
                handoff_done = True
                break
"##,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn pause_graceful_creates_checkpoints_handoffs_manifest_and_kills_without_orphans() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_lead_script(&lead_script);
        write_fake_worker_script(&worker_script);

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 5

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_INPUT_LOG", "LEAD_AUTO_HANDOFF", "WORKER_TOK_OUT", "WORKER_INPUT_LOG", "WORKER_AUTO_HANDOFF", "WORKER_CHILD_PID_OUT", "WORKER_MAKE_CHANGES"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_INPUT_LOG", "WORKER_AUTO_HANDOFF", "WORKER_CHILD_PID_OUT", "WORKER_MAKE_CHANGES"]
"#,
            lead_script.display(),
            worker_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let lead_tok_file = data_dir.path().join("lead.tok");
        let lead_input_log = data_dir.path().join("lead.log");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let worker_input_log = out_tmp.path().join("worker.log");
        let child_pid_file = out_tmp.path().join("grandchild.pid");
        let path_env = std::env::var("PATH").unwrap_or_default();

        let spawn_lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead_fake",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-p1",
                    "env": {
                        "PATH": path_env,
                        "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                        "LEAD_INPUT_LOG": lead_input_log.display().to_string(),
                        "LEAD_AUTO_HANDOFF": "1",
                        "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
                        "WORKER_INPUT_LOG": worker_input_log.display().to_string(),
                        "WORKER_AUTO_HANDOFF": "1",
                        "WORKER_CHILD_PID_OUT": child_pid_file.display().to_string(),
                        "WORKER_MAKE_CHANGES": "1",
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "spawn lead: {spawn_lead:?}");
        let lead_tok = wait_for_file(&lead_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        let run_id = "run-lead-p1";
        let list_resp = rpc.call(METHOD_RUN_LIST, serde_json::json!({})).await;
        let runs: Vec<RunInfo> = serde_json::from_value(list_resp["result"].clone()).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id.as_str(), run_id);
        assert_eq!(runs[0].status, RunStatus::Active);

        let tc = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_tok,
                    "task": {
                        "id": "TASK-A1-1",
                        "goal": "Feature em andamento",
                        "acceptance": ["Funciona"],
                        "allowed_paths": ["**"],
                    }
                }),
            )
            .await;
        assert!(tc.get("error").is_none(), "task_create: {tc:?}");

        let ws_resp = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_tok,
                    "profile": "worker_fake",
                    "task_id": "TASK-A1-1",
                }),
            )
            .await;
        assert!(ws_resp.get("error").is_none(), "agent.spawn: {ws_resp:?}");
        let worker_spawned: AgentSpawnResult =
            serde_json::from_value(ws_resp["result"].clone()).unwrap();

        let worker_tok = wait_for_file(&worker_tok_file).await;
        let grandchild_pid: u32 = wait_for_file(&child_pid_file).await.parse().unwrap();

        // Worker chega a Idle, depois fica Busy e recebe mensagem real que ficará pendente no inbox.
        send_claude_hook(
            &mut rpc,
            &worker_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;
        send_claude_hook(
            &mut rpc,
            &worker_tok,
            "UserPromptSubmit",
            serde_json::json!({}),
        )
        .await;

        let msg_resp = rpc
            .call(
                METHOD_MSG_SEND,
                serde_json::json!({
                    "token": lead_tok,
                    "to": worker_spawned.session_id.as_str(),
                    "kind": "info",
                    "body": "Mensagem pendente antes da pausa",
                }),
            )
            .await;
        assert!(msg_resp.get("error").is_none(), "msg.send: {msg_resp:?}");

        // Worker volta a Idle após concluir o turno anterior.
        send_claude_hook(
            &mut rpc,
            &worker_tok,
            "Stop",
            serde_json::json!({ "session_id": "native-worker-1" }),
        )
        .await;

        // Dispara pausa via token do lead (caminho da tool MCP `pause_run`).
        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({
                    "token": lead_tok,
                    "reason": "user_pause",
                }),
            )
            .await;
        assert!(pause_resp.get("error").is_none(), "run.pause: {pause_resp:?}");
        let pause_info: RunInfo = serde_json::from_value(pause_resp["result"].clone()).unwrap();
        assert_eq!(pause_info.status, RunStatus::Pausing);

        // Aguarda a pausa graciosa concluir e verifica o manifesto completo.
        let paused_info = wait_run_paused(&mut rpc, run_id).await;
        assert!(paused_info.sessions.is_empty());
        let manifest = paused_info.manifest.expect("manifesto presente em PAUSED");
        assert!(manifest.clean);
        assert_eq!(manifest.reason, PauseReason::UserPause);
        assert_eq!(
            manifest.lead.handoff.as_deref(),
            Some(Path::new(".octryx/handoff.md"))
        );
        assert!(manifest.lead.native_session_id.is_some());
        assert_eq!(manifest.sessions.len(), 1);

        let w_man = &manifest.sessions[0];
        assert_eq!(w_man.session_id, worker_spawned.session_id);
        assert_eq!(
            w_man.task_id.as_ref().map(|t| t.as_str()),
            Some("TASK-A1-1")
        );
        assert_eq!(w_man.round, Some(1));
        assert_eq!(
            w_man.handoff.as_deref(),
            Some(Path::new(".octryx/handoff.md"))
        );
        assert!(w_man.native_session_id.is_some());
        assert_eq!(
            manifest
                .pending_inbox
                .get(worker_spawned.session_id.as_str())
                .copied(),
            Some(1),
            "mensagem real deveria seguir pendente e instrução interna de pausa descartada"
        );
        assert!(manifest.elapsed_minutes.contains_key("TASK-A1-1"));

        // Verifica manifesto espelhado em disco e no evento runs.<run>.paused.
        let manifest_path = data_dir
            .path()
            .join("runs")
            .join(run_id)
            .join("manifest.json");
        let disk_manifest: CheckpointManifest =
            serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
        assert_eq!(disk_manifest, manifest);

        let paused_events = daemon
            .bus()
            .list(
                &SubjectFilter::parse(&format!("runs.{run_id}.paused")).unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap();
        assert_eq!(paused_events.len(), 1);
        let ev_manifest: CheckpointManifest =
            serde_json::from_value(paused_events[0].event.payload.clone()).unwrap();
        assert_eq!(ev_manifest, manifest);

        // Verifica ref de checkpoint no worktree do worker: contém arquivo novo e modificado,
        // enquanto branch e working tree permanecem intactos.
        let ckpt_ref = w_man
            .checkpoint_ref
            .as_deref()
            .expect("checkpoint_ref do worker");
        assert_eq!(
            ckpt_ref,
            format!("refs/octryx/checkpoints/{run_id}/TASK-A1-1/1")
        );

        let show_files = git_in(
            &worker_spawned.worktree,
            &["show", "--pretty=format:", "--name-only", ckpt_ref],
        )
        .await;
        assert!(
            show_files.lines().any(|l| l == "README.md"),
            "README.md modificado deveria estar no checkpoint: {show_files}"
        );
        assert!(
            show_files.lines().any(|l| l == "src/feature.rs"),
            "src/feature.rs novo deveria estar no checkpoint: {show_files}"
        );

        let cat_new = git_in(
            &worker_spawned.worktree,
            &["cat-file", "-p", &format!("{ckpt_ref}:src/feature.rs")],
        )
        .await;
        assert!(cat_new.contains("pub fn nova() -> i32 { 42 }"));

        let branch_now = git_in(&worker_spawned.worktree, &["branch", "--show-current"]).await;
        assert_eq!(branch_now, worker_spawned.branch);

        let status_now = git_in(&worker_spawned.worktree, &["status", "--porcelain"]).await;
        assert!(status_now.contains("M README.md"), "status: {status_now}");
        assert!(
            status_now.contains("?? src/feature.rs") || status_now.contains("?? src/"),
            "status: {status_now}"
        );

        // Sessões encerraram e processo neto foi encerrado sem órfãos.
        let live_sessions = rpc
            .call(
                METHOD_SESSION_LIST,
                serde_json::json!({ "include_exited": false }),
            )
            .await;
        assert!(live_sessions["result"].as_array().unwrap().is_empty());
        wait_pid_dead(grandchild_pid).await;

        // Enquanto pausada, não despacha novas tasks.
        let blocked_create = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_tok,
                    "task": {
                        "id": "TASK-NOPE",
                        "goal": "Não deveria criar",
                        "acceptance": ["x"],
                        "allowed_paths": ["*"],
                    }
                }),
            )
            .await;
        assert!(blocked_create.get("error").is_some());

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pause_skips_injection_for_needs_attention_and_sets_handoff_null() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_lead_script(&lead_script);
        write_fake_worker_script(&worker_script);

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 3

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_AUTO_HANDOFF", "WORKER_TOK_OUT", "WORKER_INPUT_LOG"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_INPUT_LOG"]
"#,
            lead_script.display(),
            worker_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let lead_tok_file = data_dir.path().join("lead.tok");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let worker_input_log = out_tmp.path().join("worker.log");
        let path_env = std::env::var("PATH").unwrap_or_default();

        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-na",
                "env": {
                    "PATH": path_env,
                    "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                    "LEAD_AUTO_HANDOFF": "1",
                    "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
                    "WORKER_INPUT_LOG": worker_input_log.display().to_string(),
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
        let lead_tok = wait_for_file(&lead_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        rpc.call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "TASK-NA-1",
                    "goal": "Worker em NeedsAttention",
                    "acceptance": ["ok"],
                    "allowed_paths": ["**"],
                }
            }),
        )
        .await;

        rpc.call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "worker_fake",
                "task_id": "TASK-NA-1",
            }),
        )
        .await;
        let worker_tok = wait_for_file(&worker_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &worker_tok,
            "Notification",
            serde_json::json!({ "notification_type": "permission_prompt" }),
        )
        .await;

        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({
                    "run_id": "run-lead-na",
                    "reason": "user_pause",
                }),
            )
            .await;
        assert!(
            pause_resp.get("error").is_none(),
            "run.pause: {pause_resp:?}"
        );
        let info: RunInfo = serde_json::from_value(pause_resp["result"].clone()).unwrap();
        assert_eq!(info.status, RunStatus::Paused);
        let manifest = info.manifest.unwrap();
        assert_eq!(
            manifest.lead.handoff.as_deref(),
            Some(Path::new(".octryx/handoff.md"))
        );
        assert_eq!(manifest.sessions.len(), 1);
        assert_eq!(
            manifest.sessions[0].last_state,
            SessionState::NeedsAttention
        );
        assert_eq!(manifest.sessions[0].handoff, None);

        let worker_log = fs::read_to_string(&worker_input_log).unwrap_or_default();
        assert!(
            !worker_log.contains("[octryx]") && !worker_log.contains("handoff"),
            "sessão em NeedsAttention não pode receber injeção: {worker_log:?}"
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn lead_exited_triggers_graceful_pause_of_workers() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_lead_script(&lead_script);
        write_fake_worker_script(&worker_script);

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 5

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_EXIT_FLAG", "WORKER_TOK_OUT", "WORKER_AUTO_HANDOFF", "WORKER_MAKE_CHANGES"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_AUTO_HANDOFF", "WORKER_MAKE_CHANGES"]
"#,
            lead_script.display(),
            worker_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let lead_tok_file = data_dir.path().join("lead.tok");
        let lead_exit_flag = data_dir.path().join("lead.exit");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let path_env = std::env::var("PATH").unwrap_or_default();

        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-ex",
                "env": {
                    "PATH": path_env,
                    "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                    "LEAD_EXIT_FLAG": lead_exit_flag.display().to_string(),
                    "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
                    "WORKER_AUTO_HANDOFF": "1",
                    "WORKER_MAKE_CHANGES": "1",
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
        let lead_tok = wait_for_file(&lead_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        rpc.call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "TASK-LE-1",
                    "goal": "Worker pausado quando lead sai",
                    "acceptance": ["ok"],
                    "allowed_paths": ["**"],
                }
            }),
        )
        .await;

        rpc.call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "worker_fake",
                "task_id": "TASK-LE-1",
            }),
        )
        .await;
        let worker_tok = wait_for_file(&worker_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &worker_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        // Lead encerra normalmente (`exit 0`).
        fs::write(&lead_exit_flag, "1").unwrap();

        let paused_info = wait_run_paused(&mut rpc, "run-lead-ex").await;
        let manifest = paused_info.manifest.unwrap();
        assert_eq!(manifest.reason, PauseReason::LeadExited);
        assert_eq!(manifest.lead.handoff, None);
        assert_eq!(manifest.sessions.len(), 1);
        assert_eq!(
            manifest.sessions[0].handoff.as_deref(),
            Some(Path::new(".octryx/handoff.md"))
        );
        assert!(manifest.sessions[0].checkpoint_ref.is_some());

        let live = rpc
            .call(
                METHOD_SESSION_LIST,
                serde_json::json!({ "include_exited": false }),
            )
            .await;
        assert!(live["result"].as_array().unwrap().is_empty());

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pause_cancels_in_progress_checks_without_waiting_full_timeout() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_lead_script(&lead_script);
        write_fake_worker_script(&worker_script);

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 1

[checks]
timeout_seconds = 60

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_AUTO_HANDOFF", "WORKER_TOK_OUT", "WORKER_AUTO_HANDOFF"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_AUTO_HANDOFF"]
"#,
            lead_script.display(),
            worker_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let lead_tok_file = data_dir.path().join("lead.tok");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let path_env = std::env::var("PATH").unwrap_or_default();

        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-chk",
                "env": {
                    "PATH": path_env,
                    "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                    "LEAD_AUTO_HANDOFF": "1",
                    "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
                    "WORKER_AUTO_HANDOFF": "1",
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
        let lead_tok = wait_for_file(&lead_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        rpc.call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "TASK-CHK-1",
                    "goal": "Check demorado cancelado na pausa",
                    "acceptance": ["ok"],
                    "allowed_paths": ["src/**"],
                    "checks": ["sleep 30"],
                }
            }),
        )
        .await;

        let ws_resp = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_tok,
                    "profile": "worker_fake",
                    "task_id": "TASK-CHK-1",
                }),
            )
            .await;
        let worker_spawned: AgentSpawnResult =
            serde_json::from_value(ws_resp["result"].clone()).unwrap();
        let worker_tok = wait_for_file(&worker_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &worker_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        // Cria um commit no worktree sem disparar hook e envia `task.signal` submitted.
        fs::create_dir_all(worker_spawned.worktree.join("src")).unwrap();
        fs::write(worker_spawned.worktree.join("src/a.rs"), "pub fn a() {}\n").unwrap();
        git_in(&worker_spawned.worktree, &["add", "src/a.rs"]).await;
        git_in(
            &worker_spawned.worktree,
            &["commit", "--quiet", "-m", "work"],
        )
        .await;
        let head = git_in(&worker_spawned.worktree, &["rev-parse", "HEAD"]).await;

        let sig_resp = rpc
            .call(
                METHOD_TASK_SIGNAL,
                serde_json::json!({
                    "token": worker_tok,
                    "signal": { "kind": "submitted", "commit": head }
                }),
            )
            .await;
        assert!(sig_resp.get("error").is_none(), "task.signal: {sig_resp:?}");

        let tid = TaskId::new("TASK-CHK-1").unwrap();
        for _ in 0..100 {
            let st = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
            if st.status == TaskStatus::Checking {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            daemon
                .bus()
                .get_task_state(&tid)
                .await
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::Checking
        );

        let started_pause = std::time::Instant::now();
        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({
                    "run_id": "run-lead-chk",
                    "reason": "user_pause",
                }),
            )
            .await;
        assert!(
            pause_resp.get("error").is_none(),
            "run.pause: {pause_resp:?}"
        );
        assert!(
            started_pause.elapsed() < Duration::from_secs(5),
            "pausa não deveria esperar sleep 30"
        );
        assert_eq!(
            daemon
                .bus()
                .get_task_state(&tid)
                .await
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::Checking
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn paused_event_records_end_of_pause_timestamp() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        write_fake_lead_script(&lead_script);

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[notify]
command = []

[pause]
grace_seconds = 1

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT"]
"#,
            lead_script.display(),
        );
        init_git_repo_with_commit(repo, &toml).await;

        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 10, 0, 0).unwrap();
        let clock = Arc::new(ManualClock::new(t0));
        let bus: Arc<dyn EventBus> = Arc::new(
            SqliteBus::open_with_clock(data_dir.path().join("octryx.db"), Arc::clone(&clock) as _)
                .unwrap(),
        );
        let daemon = start_daemon_with_bus(
            DaemonConfig {
                data_dir: data_dir.path().to_path_buf(),
                rebuild_projections: false,
            },
            bus,
            Arc::clone(&clock) as _,
        )
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let lead_tok_file = data_dir.path().join("lead.tok");
        let path_env = std::env::var("PATH").unwrap_or_default();
        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-ts",
                "env": {
                    "PATH": path_env,
                    "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
        let lead_tok = wait_for_file(&lead_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        let run_id = "run-lead-ts";
        let sock = daemon.socket_path().to_path_buf();
        let pause_task = tokio::spawn(async move {
            let mut client = RpcClient::connect(&sock).await;
            client
                .call(
                    METHOD_RUN_PAUSE,
                    serde_json::json!({ "run_id": run_id, "reason": "user_pause" }),
                )
                .await
        });

        let pausing_filter = SubjectFilter::parse(&format!("runs.{run_id}.pausing")).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let pausing_ev = loop {
            let evs = daemon
                .bus()
                .list(&pausing_filter, Some(1), 10)
                .await
                .unwrap();
            if let Some(first) = evs.into_iter().next() {
                break first.event;
            }
            assert!(tokio::time::Instant::now() < deadline, "timeout pausing");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(pausing_ev.ts, t0);

        // Enquanto a pausa aguarda `grace_seconds`, o relógio avança 35 s até o fim da pausa.
        clock.advance(ChronoDuration::seconds(35));
        let expected_end = t0 + ChronoDuration::seconds(35);

        let pause_resp = pause_task.await.unwrap();
        assert!(pause_resp.get("error").is_none(), "{pause_resp:?}");

        let paused_info = wait_run_paused(&mut rpc, run_id).await;
        let manifest = paused_info.manifest.unwrap();
        assert_eq!(manifest.paused_at, expected_end);

        let paused_evs = daemon
            .bus()
            .list(
                &SubjectFilter::parse(&format!("runs.{run_id}.paused")).unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap();
        assert_eq!(paused_evs.len(), 1);
        assert_eq!(paused_evs[0].event.ts, expected_end);
        assert!(paused_evs[0].event.ts > pausing_ev.ts);

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

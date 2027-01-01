use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use octryx_bus::{EventBus, SqliteBus};
use octryx_core::api::{
    AgentSpawnResult, AgentSpawnedPayload, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE,
    METHOD_HOOK_REPORT, METHOD_INBOX_READ, METHOD_MSG_SEND, METHOD_RUN_END, METHOD_RUN_GET,
    METHOD_RUN_RESUME, METHOD_SESSION_GET, METHOD_SESSION_LIST, METHOD_SESSION_SPAWN, PauseReason,
    RunInfo, RunResumeResult, RunStatus, SessionInfo, SessionSpawnResult,
};
use octryx_core::{
    EventBuilder, EventId, Participant, RunId, SessionId, SessionRole, SessionState, Subject,
};
use octryxd::runs::{RunPausingPayload, RunStartedPayload};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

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

struct ChildProcessGuard {
    child: Option<Child>,
}

impl ChildProcessGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    async fn kill_sigkill_and_wait(&mut self) -> u32 {
        let pid = self
            .child
            .as_ref()
            .and_then(Child::id)
            .expect("processo filho sem PID");
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .await;
        if let Some(mut c) = self.child.take() {
            let _ = c.wait().await;
        }
        pid
    }

    async fn stop_gracefully(&mut self) {
        if let Some(mut c) = self.child.take() {
            if let Some(pid) = c.id() {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status()
                    .await;
            }
            if tokio::time::timeout(Duration::from_secs(3), c.wait())
                .await
                .is_err()
            {
                let _ = c.kill().await;
                let _ = c.wait().await;
            }
        }
    }
}

impl Drop for ChildProcessGuard {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.start_kill();
        }
    }
}

async fn is_pid_alive(pid: u32) -> bool {
    let Ok(status) = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
    else {
        return false;
    };
    status.success()
}

async fn wait_for_pid_dead(pid: u32) {
    for _ in 0..100 {
        if !is_pid_alive(pid).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("processo órfão PID {pid} permaneceu vivo após término/queda");
}

async fn wait_for_socket(sock: &Path, log_path: &Path) {
    for _ in 0..200 {
        if sock.exists() && UnixStream::connect(sock).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let logs = fs::read_to_string(log_path).unwrap_or_default();
    panic!(
        "socket {} não ficou disponível a tempo; log:\n{logs}",
        sock.display()
    );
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

fn write_fake_agent_script(path: &Path, role_env_prefix: &str) {
    let body = format!(
        r##"#!/usr/bin/env python3
import os, sys

tok = os.environ.get("OCTRYX_SESSION_TOKEN", "")
tok_out = os.environ.get("{prefix}_TOK_OUT", "")
if tok_out:
    with open(tok_out, "w") as f:
        f.write(tok)

sys.stdout.write("Ready\n")
sys.stdout.flush()

for line in sys.stdin:
    pass
"##,
        prefix = role_env_prefix
    );
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_fake_approved_reviewer(dir: &Path) -> PathBuf {
    let p = dir.join("fake_reviewer.py");
    fs::write(
        &p,
        r##"#!/usr/bin/env python3
import json
print(json.dumps({
    "verdict": "approved",
    "summary": "Aprovado após recuperação de queda.",
    "items": []
}))
"##,
    )
    .unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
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

async fn spawn_octryxd_subprocess(data_dir: &Path, reviewer_path: &Path) -> ChildProcessGuard {
    let bin = env!("CARGO_BIN_EXE_octryxd");
    let log_path = data_dir.join("octryxd-stderr.log");
    let log_file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .unwrap();
    let mut cmd = Command::new(bin);
    cmd.args(["--data-dir", &data_dir.display().to_string()])
        .env("OCTRYX_REVIEWER_BIN", reviewer_path)
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_file))
        .stdin(Stdio::null());
    let child = cmd.spawn().expect("falha ao iniciar binário octryxd");
    wait_for_socket(&data_dir.join("octryxd.sock"), &log_path).await;
    ChildProcessGuard::new(child)
}

#[tokio::test]
async fn sigkill_recovery_rebuilds_manifest_as_daemon_crash_and_resumes_without_orphans() {
    tokio::time::timeout(Duration::from_secs(45), async {
        // `--data-dir` temporário e curto para respeitar limite de socket Unix no macOS.
        let data_dir = tempfile::Builder::new()
            .prefix("oxk7")
            .tempdir_in("/tmp")
            .unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");
        let reviewer_script = write_fake_approved_reviewer(repo);

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 1
keep_checkpoints = false

[roles.reviewer]
profile = "revisor"

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "WORKER_TOK_OUT"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT"]

[agents.revisor]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH"]
"#,
            lead_script.display(),
            worker_script.display(),
            reviewer_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let mut daemon1 = spawn_octryxd_subprocess(data_dir.path(), &reviewer_script).await;
        let daemon1_pid = daemon1.pid().expect("daemon1 pid");
        let sock_path = data_dir.path().join("octryxd.sock");

        let lead_tok_file = data_dir.path().join("lead.tok");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let path_env = std::env::var("PATH").unwrap_or_default();
        let env_map = serde_json::json!({
            "PATH": path_env,
            "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
            "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
        });

        let old_lead_pid: u32;
        let old_worker_pid: u32;
        let worker_wt: PathBuf;

        {
            let mut rpc = RpcClient::connect(&sock_path).await;
            let s_resp = rpc
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": "lead_fake",
                        "role": "lead",
                        "workdir": repo,
                        "session_id": "lead-k7",
                        "env": env_map,
                        "cols": 80,
                        "rows": 24,
                    }),
                )
                .await;
            assert!(s_resp.get("error").is_none(), "spawn lead: {s_resp:?}");
            let lead_spawned: SessionSpawnResult =
                serde_json::from_value(s_resp["result"].clone()).unwrap();
            old_lead_pid = lead_spawned.pid;
            let lead_tok = wait_for_file(&lead_tok_file).await;
            send_claude_hook(
                &mut rpc,
                &lead_tok,
                "SessionStart",
                serde_json::json!({ "source": "startup" }),
            )
            .await;

            let tc_resp = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({
                        "token": lead_tok,
                        "task": {
                            "id": "TASK-K7-1",
                            "goal": "Sobreviver a kill -9 do daemon",
                            "acceptance": ["recuperar trabalho e inbox"],
                            "allowed_paths": ["src/**"],
                        }
                    }),
                )
                .await;
            assert!(tc_resp.get("error").is_none(), "task_create: {tc_resp:?}");

            let ws_resp = rpc
                .call(
                    METHOD_AGENT_SPAWN,
                    serde_json::json!({
                        "token": lead_tok,
                        "profile": "worker_fake",
                        "task_id": "TASK-K7-1",
                    }),
                )
                .await;
            assert!(ws_resp.get("error").is_none(), "agent_spawn: {ws_resp:?}");
            let worker_spawned: AgentSpawnResult =
                serde_json::from_value(ws_resp["result"].clone()).unwrap();
            let ws_info_resp = rpc
                .call(
                    METHOD_SESSION_GET,
                    serde_json::json!({ "session_id": worker_spawned.session_id }),
                )
                .await;
            let worker_info: SessionInfo =
                serde_json::from_value(ws_info_resp["result"].clone()).unwrap();
            old_worker_pid = worker_info.pid.expect("worker pid");
            worker_wt = worker_spawned.worktree;
            let worker_tok = wait_for_file(&worker_tok_file).await;
            send_claude_hook(
                &mut rpc,
                &worker_tok,
                "SessionStart",
                serde_json::json!({ "source": "startup" }),
            )
            .await;

            // Worker faz alterações no worktree e tem mensagem não confirmada no inbox.
            fs::create_dir_all(worker_wt.join("src")).unwrap();
            fs::write(
                worker_wt.join("src/recovery.rs"),
                "pub fn crash_ok() -> bool { true }\n",
            )
            .unwrap();

            let msg_resp = rpc
                .call(
                    METHOD_MSG_SEND,
                    serde_json::json!({
                        "token": lead_tok,
                        "to": worker_spawned.session_id,
                        "kind": "info",
                        "body": "Preservar mensagem pendente mesmo após kill -9",
                        "expects_reply": false,
                    }),
                )
                .await;
            assert!(msg_resp.get("error").is_none(), "msg.send: {msg_resp:?}");

            assert!(is_pid_alive(old_lead_pid).await);
            assert!(is_pid_alive(old_worker_pid).await);
        }

        // Mata o octryxd abruptamente com SIGKILL (`kill -9`).
        let killed_pid = daemon1.kill_sigkill_and_wait().await;
        assert_eq!(killed_pid, daemon1_pid);
        wait_for_pid_dead(daemon1_pid).await;
        wait_for_pid_dead(old_lead_pid).await;
        wait_for_pid_dead(old_worker_pid).await;

        // Garante que recuperação não depende de arquivo manifesto prévio em disco.
        let runs_dir = data_dir.path().join("runs");
        if runs_dir.exists() {
            fs::remove_dir_all(&runs_dir).unwrap();
        }

        // Reinicia o octryxd no mesmo --data-dir.
        let mut daemon2 = spawn_octryxd_subprocess(data_dir.path(), &reviewer_script).await;
        let mut rpc2 = RpcClient::connect(&sock_path).await;

        let get_resp = rpc2
            .call(
                METHOD_RUN_GET,
                serde_json::json!({ "run_id": "run-lead-k7" }),
            )
            .await;
        assert!(get_resp.get("error").is_none(), "run.get: {get_resp:?}");
        let info: RunInfo = serde_json::from_value(get_resp["result"].clone()).unwrap();
        assert_eq!(info.status, RunStatus::Paused);
        let manifest = info
            .manifest
            .expect("manifesto deve ser reconstruído do log");
        assert_eq!(manifest.reason, PauseReason::DaemonCrash);
        assert!(!manifest.clean);
        assert_eq!(manifest.lead.profile, "lead_fake");
        assert_eq!(manifest.sessions.len(), 1);
        assert_eq!(
            manifest.sessions[0].task_id.as_ref().map(|t| t.as_str()),
            Some("TASK-K7-1")
        );
        assert!(manifest.sessions[0].checkpoint_ref.is_some());
        assert_eq!(
            manifest
                .pending_inbox
                .get(manifest.sessions[0].session_id.as_str())
                .copied(),
            Some(1)
        );
        assert!(
            data_dir
                .path()
                .join("runs/run-lead-k7/manifest.json")
                .is_file(),
            "manifest.json reconstruído deve ser gravado em runs/<run>/"
        );

        // Sessões anteriores precisam constar como daemon_restart no registro.
        let sessions_resp = rpc2
            .call(
                METHOD_SESSION_LIST,
                serde_json::json!({ "include_exited": true }),
            )
            .await;
        let all_sessions: Vec<SessionInfo> =
            serde_json::from_value(sessions_resp["result"].clone()).unwrap();
        assert!(all_sessions.iter().any(|s| {
            s.session_id.as_str() == "lead-k7" && s.end_reason.as_deref() == Some("daemon_restart")
        }));

        // Retoma a run após a queda e conclui até APPROVED + run.end sem órfãos.
        fs::write(&lead_tok_file, "").unwrap();
        fs::write(&worker_tok_file, "").unwrap();
        let res_resp = rpc2
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-k7",
                    "env": env_map,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(res_resp.get("error").is_none(), "run.resume: {res_resp:?}");
        let resumed: RunResumeResult = serde_json::from_value(res_resp["result"].clone()).unwrap();
        assert_eq!(resumed.run_id.as_str(), "run-lead-k7");
        assert!(resumed.divergences.is_empty());

        let new_lead_tok = wait_for_file(&lead_tok_file).await;
        let new_worker_tok = wait_for_file(&worker_tok_file).await;
        send_claude_hook(
            &mut rpc2,
            &new_lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;
        send_claude_hook(
            &mut rpc2,
            &new_worker_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        // Mensagem pendente anterior à queda foi reentregue ao novo worker.
        let inbox_resp = rpc2
            .call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": new_worker_tok, "max": 10 }),
            )
            .await;
        let inbox_items = inbox_resp["result"]["items"].as_array().unwrap();
        assert!(
            inbox_items.iter().any(|it| {
                it["body"]
                    .as_str()
                    .is_some_and(|b| b.contains("Preservar mensagem pendente mesmo após kill -9"))
            }),
            "inbox recuperado: {inbox_items:?}"
        );

        // Alteração pré-queda continua intacta no worktree; worker commita (com env do PTY) para disparar ciclo até APPROVED.
        assert!(worker_wt.join("src/recovery.rs").is_file());
        git_in(&worker_wt, &["add", "src/recovery.rs"]).await;
        let commit_out = Command::new("git")
            .args([
                "commit",
                "--quiet",
                "-m",
                "[TASK-K7-1] concluída após recuperação de queda",
            ])
            .current_dir(&worker_wt)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("OCTRYX_SESSION_TOKEN", &new_worker_tok)
            .env("OCTRYX_DATA_DIR", data_dir.path())
            .output()
            .await
            .unwrap();
        assert!(
            commit_out.status.success(),
            "git commit do worker falhou: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );

        let mut approved = false;
        let mut last_task_resp = Value::Null;
        for _ in 0..150 {
            let t_resp = rpc2
                .call("task.get", serde_json::json!({ "task_id": "TASK-K7-1" }))
                .await;
            if t_resp["result"]["status"] == "APPROVED" {
                approved = true;
                break;
            }
            last_task_resp = t_resp;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            approved,
            "task recuperada deveria alcançar approved; último estado: {last_task_resp:?}"
        );

        let end_resp = rpc2
            .call(
                METHOD_RUN_END,
                serde_json::json!({ "run_id": "run-lead-k7" }),
            )
            .await;
        assert!(end_resp.get("error").is_none(), "run.end: {end_resp:?}");
        assert_eq!(end_resp["result"]["status"], "ENDED");

        let active_resp = rpc2
            .call(
                METHOD_SESSION_LIST,
                serde_json::json!({ "include_exited": false }),
            )
            .await;
        let active_sessions: Vec<SessionInfo> =
            serde_json::from_value(active_resp["result"].clone()).unwrap();
        assert!(
            active_sessions.is_empty(),
            "nenhuma sessão ativa órfã deve restar após /end: {active_sessions:?}"
        );

        daemon2.stop_gracefully().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn crash_during_pausing_recovers_from_log_with_daemon_crash_and_resumes() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        write_fake_agent_script(&lead_script, "LEAD");
        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT"]
"#,
            lead_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let db_path = data_dir.path().join("octryx.db");
        let run_id = RunId::new("run-lead-pausing").unwrap();
        let lead_sid = SessionId::new("lead-pausing").unwrap();
        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();

        // Simula no log uma run que caiu enquanto estava em PAUSING (sem manifest.json no disco).
        {
            let bus = SqliteBus::open(&db_path).unwrap();
            let spawned = AgentSpawnedPayload {
                session: SessionInfo {
                    function: None,
                    permissions: vec![],
                    session_id: lead_sid.clone(),
                    profile: "lead_fake".to_string(),
                    adapter: "claude-code".to_string(),
                    role: SessionRole::Lead,
                    state: SessionState::Idle,
                    pid: Some(99998),
                    workdir: repo.to_path_buf(),
                    task_id: None,
                    native_session_id: None,
                    started_at: t0,
                    ended_at: None,
                    end_reason: None,
                    warning: None,
                    sandbox: Default::default(),
                    attached_clients: 0,
                },
                program: lead_script.display().to_string(),
                args: vec![],
                env_keys: vec!["PATH".to_string()],
                harness_version: None,
                model: None,
                sandbox: Default::default(),
            };
            bus.publish(
                EventBuilder::new(
                    Subject::agent("lead-pausing", "spawned").unwrap(),
                    "spawned",
                )
                .run_id(run_id.clone())
                .payload(serde_json::to_value(spawned).unwrap())
                .build_with_source(Participant::Core, EventId::new(), t0),
            )
            .await
            .unwrap();

            bus.publish(
                EventBuilder::new(Subject::run(&run_id, "started").unwrap(), "started")
                    .run_id(run_id.clone())
                    .payload(
                        serde_json::to_value(RunStartedPayload {
                            run_id: run_id.clone(),
                            lead_session_id: lead_sid.clone(),
                            profile: "lead_fake".to_string(),
                            workdir: repo.to_path_buf(),
                            managed_worktree: false,
                            lead_no_sandbox: false,
                        })
                        .unwrap(),
                    )
                    .build_with_source(
                        Participant::Core,
                        EventId::new(),
                        t0 + chrono::Duration::seconds(1),
                    ),
            )
            .await
            .unwrap();

            bus.publish(
                EventBuilder::new(Subject::run(&run_id, "pausing").unwrap(), "pausing")
                    .run_id(run_id.clone())
                    .payload(
                        serde_json::to_value(RunPausingPayload {
                            run_id: run_id.clone(),
                            reason: PauseReason::UserPause,
                            lead_session_id: lead_sid.clone(),
                        })
                        .unwrap(),
                    )
                    .build_with_source(
                        Participant::Core,
                        EventId::new(),
                        t0 + chrono::Duration::seconds(10),
                    ),
            )
            .await
            .unwrap();
        }

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: true,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let get_resp = rpc
            .call(
                METHOD_RUN_GET,
                serde_json::json!({ "run_id": "run-lead-pausing" }),
            )
            .await;
        assert!(get_resp.get("error").is_none(), "run.get: {get_resp:?}");
        let info: RunInfo = serde_json::from_value(get_resp["result"].clone()).unwrap();
        assert_eq!(info.status, RunStatus::Paused);
        let manifest = info.manifest.unwrap();
        assert_eq!(manifest.reason, PauseReason::DaemonCrash);
        assert!(!manifest.clean);
        assert_eq!(manifest.lead.last_state, SessionState::Idle);

        let lead_tok_file = data_dir.path().join("lead.tok");
        let path_env = std::env::var("PATH").unwrap_or_default();
        let res_resp = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-pausing",
                    "env": {
                        "PATH": path_env,
                        "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(res_resp.get("error").is_none(), "run.resume: {res_resp:?}");
        let _ = wait_for_file(&lead_tok_file).await;

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

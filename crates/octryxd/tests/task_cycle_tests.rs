use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use octryx_adapters::{Adapter, AdapterError, SessionSpec, SpawnPlan, StateDetector, VersionCheck};
use octryx_core::api::{
    AgentSpawnResult, ERR_FORBIDDEN, ERR_INVALID_TOKEN, InboxReadResult, METHOD_AGENT_REVIEW,
    METHOD_AGENT_SPAWN, METHOD_AGENT_STATUS, METHOD_AGENT_TASK_CREATE,
    METHOD_AGENT_TASK_UPDATE_BASE, METHOD_INBOX_READ, METHOD_SESSION_SPAWN, METHOD_TASK_SIGNAL,
};
use octryx_core::{
    OscSequence, ScreenView, StartupDialog, StateChange, SubjectFilter, TaskId, TaskStatus,
};
use octryxd::error::RPC_ERR_INVALID_TRANSITION;
use octryxd::{DaemonConfig, start_daemon, start_daemon_with_octryx_bin};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("falha ao rodar git");
    assert!(
        out.status.success(),
        "git {:?} falhou em {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) {
    git_in(dir, &["init", "--quiet", "-b", "main"]);
    git_in(dir, &["config", "user.name", "Octryx Test"]);
    git_in(dir, &["config", "user.email", "octryx@example.com"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn v() -> i32 { 0 }\n").unwrap();
    std::fs::write(
        dir.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    git_in(dir, &["add", "src/lib.rs", "README.md"]);
    git_in(dir, &["commit", "--quiet", "-m", "initial"]);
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

async fn wait_for_file(path: &Path) -> String {
    for _ in 0..150 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi gravado", path.display());
}

fn write_fake_octryx_signal_cli(path: &Path, call_log: Option<&Path>) {
    let log_stmt = match call_log {
        Some(p) => format!(
            "with open({:?}, 'a') as lf:\n    lf.write(' '.join(sys.argv[1:]) + '\\n')\n",
            p.display().to_string()
        ),
        None => String::new(),
    };
    fs::write(
        path,
        format!(
            r#"#!/usr/bin/env python3
import json, os, socket, subprocess, sys
{log_stmt}
if len(sys.argv) < 3 or sys.argv[1] != "signal":
    sys.exit(0)
kind = sys.argv[2]
token = os.environ.get("OCTRYX_SESSION_TOKEN", "")
data_dir = os.environ.get("OCTRYX_DATA_DIR", "")
if not token or not data_dir:
    sys.exit(0)
commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
sock_path = os.path.join(data_dir, "octryxd.sock")
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
req = {{
    "jsonrpc": "2.0",
    "id": 1,
    "method": "task.signal",
    "params": {{
        "token": token,
        "signal": {{"kind": kind, "commit": commit}},
    }},
}}
s.sendall((json.dumps(req) + "\n").encode())
s.recv(4096)
s.close()
"#
        ),
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct NullDetector;
impl StateDetector for NullDetector {
    fn on_output(&mut self, _: &[u8]) -> Option<StateChange> {
        None
    }
    fn on_osc(&mut self, _: &OscSequence) -> Option<StateChange> {
        None
    }
    fn on_screen(&mut self, _: &dyn ScreenView) -> Option<StateChange> {
        None
    }
    fn on_hook(&mut self, _: &octryx_adapters::HookEvent) -> Option<StateChange> {
        None
    }
    fn on_silence(&mut self, _: Duration) -> Option<StateChange> {
        None
    }
    fn on_exit(&mut self, _: Option<i32>) -> Option<StateChange> {
        None
    }
    fn on_startup_screen(&mut self, _: &dyn ScreenView) -> Option<StartupDialog> {
        None
    }
}

struct StubApproveReviewerAdapter(PathBuf);

impl Adapter for StubApproveReviewerAdapter {
    fn id(&self) -> &str {
        "stub-reviewer"
    }
    fn prepare(&self, _: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        Err(AdapterError::Unsupported {
            adapter: "stub".into(),
            operation: "prepare".into(),
        })
    }
    fn detector(&self, _: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(NullDetector)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, _: &str) -> VersionCheck {
        VersionCheck::not_applicable()
    }
    fn oneshot_plan(
        &self,
        _: &SessionSpec,
        prompt: &str,
        _: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        fs::write(self.0.with_extension("prompt"), prompt)?;
        Ok(SpawnPlan {
            program: self.0.display().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            files: Vec::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        Ok(stdout.trim().to_string())
    }
}

fn write_stub_approver_script(path: &Path) {
    fs::write(
        path,
        "#!/bin/sh\necho '{\"verdict\":\"approved\",\"summary\":\"ok\",\"items\":[]}'\n",
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test]
async fn task_signal_enforces_owner_role_and_handles_progress_and_blocked() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);

    let fake_script = repo.join("fake_agent.py");
    fs::write(
        &fake_script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("$ \n")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake_script, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[policy]\nlead_sandbox = \"none\"\n\n[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOK_OUT\"]\n",
            fake_script.display()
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

    let lead_tok_file = out_tmp.path().join("lead.tok");
    let w_idle_tok_file = out_tmp.path().join("w_idle.tok");
    let w_other_tok_file = out_tmp.path().join("w_other.tok");
    let path_env = std::env::var("PATH").unwrap_or_default();

    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-sig",
                "env": { "PATH": path_env, "TOK_OUT": lead_tok_file.display().to_string() },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead.get("error").is_none());
    let lead_tok = wait_for_file(&lead_tok_file).await;

    // Cria task T-SIG-1 e spawna o worker dono dela via agent.spawn.
    let create_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "T-SIG-1",
                    "goal": "Testar task.signal",
                    "acceptance": ["critério"],
                    "allowed_paths": ["src/**"],
                }
            }),
        )
        .await;
    assert!(create_resp.get("error").is_none());

    let w1_tok_file = out_tmp.path().join("w1.tok");
    let spawn_w1 = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "worker",
                "workdir": repo,
                "session_id": "w-not-owner",
                "task_id": "T-SIG-1",
                "env": { "PATH": path_env, "TOK_OUT": w_other_tok_file.display().to_string() },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_w1.get("error").is_none());
    let w_not_owner_tok = wait_for_file(&w_other_tok_file).await;

    // Worker sem task atribuída também não pode sinalizar.
    let spawn_no_task = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "worker",
                "workdir": repo,
                "session_id": "w-no-task",
                "env": { "PATH": path_env, "TOK_OUT": w_idle_tok_file.display().to_string() },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_no_task.get("error").is_none());
    let w_no_task_tok = wait_for_file(&w_idle_tok_file).await;

    // O segundo lead pertence a outra execução e não pode assumir a tarefa.
    let spawn_lead2 = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-sig-2",
                "env": { "PATH": path_env, "TOK_OUT": w1_tok_file.display().to_string() },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead2.get("error").is_none());
    let lead2_tok = wait_for_file(&w1_tok_file).await;
    fs::write(&w1_tok_file, "").unwrap();

    for (token, code) in [
        ("invalid-token", ERR_INVALID_TOKEN),
        (w_not_owner_tok.as_str(), ERR_FORBIDDEN),
        (lead2_tok.as_str(), ERR_FORBIDDEN),
    ] {
        let response = rpc
            .call(
                METHOD_AGENT_REVIEW,
                serde_json::json!({"token":token,"task_id":"T-SIG-1"}),
            )
            .await;
        assert_eq!(response["error"]["code"], code, "{response:?}");
    }

    let other_run = rpc
        .call(
            METHOD_AGENT_STATUS,
            serde_json::json!({
                "token":lead2_tok,"summary":true
            }),
        )
        .await;
    assert_eq!(
        other_run["result"]["wave_summary"]["total"], 0,
        "{other_run:?}"
    );
    let pending = rpc
        .call(
            METHOD_AGENT_STATUS,
            serde_json::json!({
                "token":lead_tok,"summary":true
            }),
        )
        .await;
    assert_eq!(pending["result"]["wave_summary"]["pending"], 1);
    let forbidden = rpc
        .call(
            METHOD_AGENT_STATUS,
            serde_json::json!({
                "token":w_not_owner_tok,"summary":true
            }),
        )
        .await;
    assert_eq!(forbidden["error"]["code"], ERR_FORBIDDEN);

    let agent_spawn = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead2_tok,
                "profile": "custom",
                "task_id": "T-SIG-1",
            }),
        )
        .await;
    assert_eq!(agent_spawn["error"]["code"], ERR_FORBIDDEN, "{agent_spawn}");
    fs::write(&lead_tok_file, "").unwrap();
    let agent_spawn = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok, "profile": "custom", "task_id": "T-SIG-1"
            }),
        )
        .await;
    assert!(agent_spawn.get("error").is_none(), "spawn: {agent_spawn:?}");
    let owner_tok = wait_for_file(&lead_tok_file).await;

    // 1. Token inválido -> ERR_INVALID_TOKEN.
    let bad_tok = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": "invalid-token",
                "signal": { "kind": "progress", "note": "oi" },
            }),
        )
        .await;
    assert_eq!(bad_tok["error"]["code"], ERR_INVALID_TOKEN);

    // 2. Lead não pode chamar task.signal -> ERR_FORBIDDEN.
    let lead_forbidden = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": lead2_tok,
                "signal": { "kind": "progress", "note": "oi" },
            }),
        )
        .await;
    assert_eq!(lead_forbidden["error"]["code"], ERR_FORBIDDEN);

    // 3. Worker sem task e worker que não é assignee -> ERR_FORBIDDEN.
    let no_task_err = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": w_no_task_tok,
                "signal": { "kind": "progress", "note": "oi" },
            }),
        )
        .await;
    assert_eq!(no_task_err["error"]["code"], ERR_FORBIDDEN);

    let not_owner_err = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": w_not_owner_tok,
                "signal": { "kind": "progress", "note": "oi" },
            }),
        )
        .await;
    assert_eq!(not_owner_err["error"]["code"], ERR_FORBIDDEN);

    // 4. Dono envia progress -> continua IN_PROGRESS e publica agents.<id>.progress.
    let prog_ok = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": owner_tok,
                "signal": { "kind": "progress", "note": "implementando" },
            }),
        )
        .await;
    assert!(prog_ok.get("error").is_none(), "progress: {prog_ok:?}");
    assert_eq!(prog_ok["result"]["status"], "IN_PROGRESS");

    // 5. Dono envia blocked -> BLOCKED.
    let blocked_ok = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": owner_tok,
                "signal": { "kind": "blocked", "reason": "falta especificação" },
            }),
        )
        .await;
    assert!(blocked_ok.get("error").is_none(), "blocked: {blocked_ok:?}");
    assert_eq!(blocked_ok["result"]["status"], "BLOCKED");
    let lead_messages = daemon
        .bus()
        .list(
            &octryx_core::SubjectFilter::parse("msgs.lead-sig").unwrap(),
            Some(1),
            50,
        )
        .await
        .unwrap();
    assert!(
        lead_messages.iter().any(|item| {
            item.event.source == octryx_core::Participant::Core
                && item
                    .event
                    .task_id
                    .as_ref()
                    .is_some_and(|t| t.as_str() == "T-SIG-1")
                && item.event.payload["body"].as_str().is_some_and(|body| {
                    body.contains("T-SIG-1 bloqueada pelo worker")
                        && body.contains("falta especificação")
                })
        }),
        "o lead recebe o desfecho da task: {lead_messages:?}"
    );

    // 6. Submeter task já BLOCKED -> RPC_ERR_INVALID_TRANSITION.
    let invalid_submit = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": owner_tok,
                "signal": { "kind": "submitted", "commit": "HEAD" },
            }),
        )
        .await;
    assert_eq!(invalid_submit["error"]["code"], RPC_ERR_INVALID_TRANSITION);

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn fake_harness_commit_triggers_post_commit_hook_checks_feedback_and_reviewing() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);

    let fake_octryx = data_dir.path().join("octryx-fake");
    write_fake_octryx_signal_cli(&fake_octryx, None);

    // Harness falso para o lead (só mantém vivo) e para o worker (emite prompt '>' para virar Idle,
    // faz commit 1 com falha de check, depois ao receber notificação no PTY faz commit 2 válido).
    let lead_script = repo.join("lead.py");
    fs::write(
        &lead_script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["LEAD_TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&lead_script, fs::Permissions::from_mode(0o755)).unwrap();

    let worker_script = repo.join("worker.py");
    fs::write(
        &worker_script,
        r#"#!/usr/bin/env python3
import os, subprocess, sys, time

with open(os.environ["WORKER_TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))

# Fica Idle antes de commitar para que a entrega reativa injete no PTY na rodada 2.
sys.stdout.write("$ ")
sys.stdout.flush()

# Commit 1: falha no check (não contém READY).
with open("src/lib.rs", "w") as f:
    f.write("pub fn v() -> i32 { 1 }\n")
subprocess.check_call(["git", "add", "src/lib.rs"])
subprocess.check_call(["git", "commit", "--quiet", "-m", "tentativa 1"])

# Aguarda a notificação de ajustes injetada no PTY pelo mecanismo da Fase 3
# (ignora o briefing inicial da task, entregue antes).
while True:
    line = sys.stdin.readline()
    if not line or "[octryx]" in line:
        break
    # Volta ao prompt para o detector registrar Idle de novo.
    sys.stdout.write("\n$ ")
    sys.stdout.flush()
with open(os.environ["WORKER_NOTIF_OUT"], "w") as f:
    f.write(line)

# Commit 2: corrige após ler .octryx/feedback.md e passa nos checks.
with open("src/lib.rs", "w") as f:
    f.write("// READY\npub fn v() -> i32 { 2 }\n")
subprocess.check_call(["git", "add", "src/lib.rs"])
subprocess.check_call(["git", "commit", "--quiet", "-m", "tentativa 2"])

time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&worker_script, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        repo.join("octryx.toml"),
        format!(
            r#"[policy]
lead_sandbox = "none"

[agents.lead_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT"]

[agents.worker_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_NOTIF_OUT"]
"#,
            lead_script.display(),
            worker_script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        fake_octryx,
    )
    .await
    .unwrap();
    let reviewer_script = data_dir.path().join("stub_reviewer.sh");
    write_stub_approver_script(&reviewer_script);
    daemon
        .sessions()
        .set_reviewer_adapter_override(Arc::new(StubApproveReviewerAdapter(reviewer_script)));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let lead_tok_file = data_dir.path().join("lead.tok");
    let worker_tok_file = out_tmp.path().join("worker.tok");
    let worker_notif_file = out_tmp.path().join("worker.notif");
    let path_env = std::env::var("PATH").unwrap_or_default();

    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-cyc",
                "env": {
                    "PATH": path_env,
                    "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
                    "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
                    "WORKER_NOTIF_OUT": worker_notif_file.display().to_string(),
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead.get("error").is_none());
    let lead_tok = wait_for_file(&lead_tok_file).await;

    let create_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "T-CYC-1",
                    "goal": "Adicionar marcador READY",
                    "acceptance": ["src/lib.rs contém READY"],
                    "allowed_paths": ["src/**"],
                    "checks": ["grep -q READY src/lib.rs"],
                }
            }),
        )
        .await;
    assert!(create_resp.get("error").is_none());

    let spawn_worker = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "worker_fake",
                "task_id": "T-CYC-1",
            }),
        )
        .await;
    assert!(
        spawn_worker.get("error").is_none(),
        "agent.spawn falhou: {spawn_worker:?}"
    );
    let spawned: AgentSpawnResult = serde_json::from_value(spawn_worker["result"].clone()).unwrap();
    let worker_tok = wait_for_file(&worker_tok_file).await;

    // Aguarda a task passar pelos checks na rodada 2 (REVIEWING/APPROVED após rodada 1 falhar).
    let task_id = TaskId::new("T-CYC-1").unwrap();
    let mut reached_review_or_approved = false;
    for _ in 0..650 {
        if let Some(st) = daemon.bus().get_task_state(&task_id).await.unwrap()
            && matches!(st.status, TaskStatus::Reviewing | TaskStatus::Approved)
        {
            reached_review_or_approved = true;
            assert_eq!(st.round, 2);
            assert!(st.last_diff_hash.is_some());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    if !reached_review_or_approved {
        // Histórico da sessão, para achar a causa quando falha só no CI.
        let ev = rpc
            .call("events.list", serde_json::json!({ "limit": 200 }))
            .await;
        for e in ev["result"].as_array().into_iter().flatten() {
            eprintln!("EV {} {} {}", e["ts"], e["subject"], e["payload"]);
        }
    }
    assert!(
        reached_review_or_approved,
        "task não chegou em REVIEWING/APPROVED: {:?} notif={:?}",
        daemon
            .bus()
            .get_task_state(&task_id)
            .await
            .unwrap()
            .map(|s| (s.status, s.round)),
        fs::read_to_string(&worker_notif_file).ok()
    );

    // Verifica arquivos .octryx/task.json e .octryx/feedback.md no worktree.
    assert!(spawned.worktree.join(".octryx/task.json").is_file());
    let feedback_md = fs::read_to_string(spawned.worktree.join(".octryx/feedback.md")).unwrap();
    assert!(feedback_md.contains("rodada 1"));
    assert!(feedback_md.contains("grep -q READY src/lib.rs"));

    // Verifica notificação injetada no PTY e mensagem no inbox do worker.
    let injected = wait_for_file(&worker_notif_file).await;
    assert!(
        injected.contains("[octryx]"),
        "esperava notificação injetada no PTY: {injected:?}"
    );

    let inbox: InboxReadResult = serde_json::from_value(
        rpc.call(
            METHOD_INBOX_READ,
            serde_json::json!({ "token": worker_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(
        inbox
            .items
            .iter()
            .any(|m| m.from == "core" && m.body == "rodada 2: veja .octryx/feedback.md"),
        "mensagem de feedback ausente no inbox: {inbox:?}"
    );

    // Verifica sequência de eventos da task.
    let events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-CYC-1.>").unwrap(),
            Some(1),
            50,
        )
        .await
        .unwrap();
    let types: Vec<&str> = events.iter().map(|e| e.event.event_type.as_str()).collect();
    assert!(
        types.starts_with(&[
            "created",
            "assigned",
            "started",
            "submitted",
            "checking",
            "checks.failed",
            "resumed",
            "submitted",
            "checking",
            "checks.passed",
        ]),
        "sequência inesperada: {types:?}"
    );

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_commit_hook_chains_existing_hook_and_ignores_commits_without_token() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);

    // Cria um hook post-commit pré-existente que termina com `exit 0`.
    let user_hook_log = out_tmp.path().join("user_hook.log");
    let octryx_hook_log = out_tmp.path().join("octryx_hook.log");
    let hooks_dir = repo.join(".git/hooks");
    fs::create_dir_all(&hooks_dir).unwrap();
    fs::write(
        hooks_dir.join("post-commit"),
        format!(
            "#!/bin/sh\necho user_hook_ran >> '{}'\nexit 0\n",
            user_hook_log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(
        hooks_dir.join("post-commit"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    let fake_octryx = data_dir.path().join("octryx-fake");
    write_fake_octryx_signal_cli(&fake_octryx, Some(&octryx_hook_log));

    let agent_script = repo.join("agent.py");
    fs::write(
        &agent_script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&agent_script, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOK_OUT\"]\n",
            agent_script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        fake_octryx,
    )
    .await
    .unwrap();
    let reviewer_script = data_dir.path().join("stub_reviewer.sh");
    write_stub_approver_script(&reviewer_script);
    daemon
        .sessions()
        .set_reviewer_adapter_override(Arc::new(StubApproveReviewerAdapter(reviewer_script)));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let lead_tok_file = out_tmp.path().join("lead.tok");
    let path_env = std::env::var("PATH").unwrap_or_default();
    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-hook",
                "env": { "PATH": path_env, "TOK_OUT": lead_tok_file.display().to_string() },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead.get("error").is_none());
    let lead_tok = wait_for_file(&lead_tok_file).await;

    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-HOOK-1",
                "goal": "Testar encadeamento do hook",
                "acceptance": ["ok"],
                "allowed_paths": ["src/**"],
            }
        }),
    )
    .await;

    fs::write(&lead_tok_file, "").unwrap();
    let spawn_worker = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "custom",
                "task_id": "T-HOOK-1",
            }),
        )
        .await;
    assert!(spawn_worker.get("error").is_none());
    let spawned: AgentSpawnResult = serde_json::from_value(spawn_worker["result"].clone()).unwrap();
    let worker_tok = wait_for_file(&lead_tok_file).await;

    // 1. Commit sem OCTRYX_SESSION_TOKEN no repositório principal:
    // o hook pré-existente roda, e o bloco do Octryx NÃO faz nada.
    fs::write(repo.join("src/lib.rs"), "pub fn v() -> i32 { 10 }\n").unwrap();
    git_in(repo, &["add", "src/lib.rs"]);
    let out = tokio::process::Command::new("git")
        .args(["commit", "--quiet", "-m", "commit humano sem token"])
        .current_dir(repo)
        .env_remove("OCTRYX_SESSION_TOKEN")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .await
        .unwrap();
    assert!(out.status.success());

    let user_log_after_human = fs::read_to_string(&user_hook_log).unwrap();
    assert_eq!(user_log_after_human.lines().count(), 1);
    assert!(
        !octryx_hook_log.exists(),
        "octryx signal não deveria ser chamado sem OCTRYX_SESSION_TOKEN"
    );

    // 2. Commit no worktree COM OCTRYX_SESSION_TOKEN:
    // o hook pré-existente continua rodando (encadeado) e `octryx signal submitted` dispara.
    fs::write(
        spawned.worktree.join("src/lib.rs"),
        "pub fn v() -> i32 { 20 }\n",
    )
    .unwrap();
    git_in(&spawned.worktree, &["add", "src/lib.rs"]);
    let out_worker = tokio::process::Command::new("git")
        .args(["commit", "--quiet", "-m", "commit worker com token"])
        .current_dir(&spawned.worktree)
        .env("OCTRYX_SESSION_TOKEN", &worker_tok)
        .env("OCTRYX_DATA_DIR", data_dir.path())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .await
        .unwrap();
    assert!(out_worker.status.success());

    let user_log_after_worker = fs::read_to_string(&user_hook_log).unwrap();
    assert_eq!(user_log_after_worker.lines().count(), 2);
    let octryx_log = fs::read_to_string(&octryx_hook_log).unwrap();
    assert!(octryx_log.contains("signal submitted"));

    let task_id = TaskId::new("T-HOOK-1").unwrap();
    let mut reached_reviewing = false;
    for _ in 0..100 {
        if let Some(st) = daemon.bus().get_task_state(&task_id).await.unwrap()
            && matches!(st.status, TaskStatus::Reviewing | TaskStatus::Approved)
        {
            reached_reviewing = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        reached_reviewing,
        "hook deveria ter levado a task até REVIEWING"
    );

    daemon.shutdown().await.unwrap();
}

/// Checks, revisão e `task.json` usam o commit de onde o worktree partiu, não a referência pedida.
#[tokio::test]
async fn checks_and_review_use_the_commit_the_worktree_started_from() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();
        init_git_repo(repo);
        let script = repo.join("agent_fake.sh");
        fs::write(
            &script,
            "#!/bin/sh\nprintf %s \"$OCTRYX_SESSION_TOKEN\" > \"${TOK_OUT:-.octryx/token}\"\nsleep 60\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[agents.lead]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOK_OUT\"]\n\n[agents.worker]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                script.display()
            ),
        )
        .unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "--quiet", "-m", "config"]);
        // O lead trabalha em outra branch, já à frente da `main`.
        git_in(repo, &["checkout", "--quiet", "-b", "trunk"]);
        fs::write(repo.join("lead.txt"), "lead\n").unwrap();
        git_in(repo, &["add", "lead.txt"]);
        git_in(repo, &["commit", "--quiet", "-m", "lead"]);

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let reviewer_script = out_tmp.path().join("reviewer.sh");
        write_stub_approver_script(&reviewer_script);
        daemon
            .sessions()
            .set_reviewer_adapter_override(Arc::new(StubApproveReviewerAdapter(
                reviewer_script.clone(),
            )));
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let lead_token_path = out_tmp.path().join("lead.tok");
        let lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead", "role": "lead", "workdir": repo,
                    "session_id": "lead-diff-base",
                    "env": {"PATH": std::env::var("PATH").unwrap_or_default(),
                            "TOK_OUT": lead_token_path},
                    "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(lead.get("error").is_none(), "{lead:?}");
        let lead_token = wait_for_file(&lead_token_path).await;

        for (id, base_ref, has_main) in [
            ("T-OMITTED", None, true),
            ("T-HEAD", Some("HEAD"), true),
            ("T-BRANCH", Some("trunk"), true),
            ("T-NO-MAIN", None, false),
        ] {
            if !has_main {
                git_in(repo, &["branch", "-D", "main"]);
            }
            let start = git_in(repo, &["rev-parse", "HEAD"]);
            let mut task = serde_json::json!({
                "id": id, "goal": "g", "acceptance": ["a"], "allowed_paths": ["src/**"],
            });
            if let Some(base_ref) = base_ref {
                task["base_ref"] = base_ref.into();
            }
            let created = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({"token": lead_token, "task": task}),
                )
                .await;
            assert!(created.get("error").is_none(), "{id}: {created:?}");
            let spawned = rpc
                .call(
                    METHOD_AGENT_SPAWN,
                    serde_json::json!({"token": lead_token, "profile": "worker", "task_id": id}),
                )
                .await;
            assert!(spawned.get("error").is_none(), "{id}: {spawned:?}");
            let spawned: AgentSpawnResult =
                serde_json::from_value(spawned["result"].clone()).unwrap();
            let worker_token = wait_for_file(&spawned.worktree.join(".octryx/token")).await;
            let task_json: Value = serde_json::from_str(
                &fs::read_to_string(spawned.worktree.join(".octryx/task.json")).unwrap(),
            )
            .unwrap();

            // O lead segue commitando fora do escopo do worker enquanto ele trabalha.
            fs::write(repo.join("lead.txt"), format!("{id}\n")).unwrap();
            git_in(repo, &["commit", "--quiet", "-am", "lead segue"]);
            fs::write(spawned.worktree.join("src/lib.rs"), format!("// entrega {id}\n")).unwrap();
            git_in(&spawned.worktree, &["commit", "--quiet", "-am", "entrega"]);
            // A base vem do log de eventos, não da memória.
            daemon.bus().recover_task_projections(true).await.unwrap();

            let signal = rpc
                .call(
                    METHOD_TASK_SIGNAL,
                    serde_json::json!({
                        "token": worker_token,
                        "signal": {"kind": "submitted", "commit": "HEAD"},
                    }),
                )
                .await;
            assert!(signal.get("error").is_none(), "{id}: {signal:?}");
            let task_id = TaskId::new(id).unwrap();
            let status = loop {
                let state = daemon.bus().get_task_state(&task_id).await.unwrap().unwrap();
                match state.status {
                    TaskStatus::Submitted | TaskStatus::Checking | TaskStatus::Reviewing => {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    status => break status,
                }
            };
            let events = daemon
                .bus()
                .list(
                    &SubjectFilter::parse(&format!("tasks.{id}.checks.*")).unwrap(),
                    Some(1),
                    10,
                )
                .await
                .unwrap();
            assert_eq!(status, TaskStatus::Approved, "{id}: {events:?}");
            let commit = git_in(&spawned.worktree, &["rev-parse","HEAD"]);
            let review = rpc.call(METHOD_AGENT_REVIEW, serde_json::json!({
                "token":lead_token,"task_id":id,"commit":commit
            })).await;
            let payload: Value = serde_json::from_str(review["result"]["untrusted_review_json"].as_str().unwrap_or_else(|| panic!("{review:?}"))).unwrap();
            assert_eq!(payload["verdict"]["summary"], "ok");
            let expected = format!("{id} · {} · {commit} · aprovada · 0 observações · merge humano", spawned.session_id);
            loop {
                let response = rpc.call(METHOD_INBOX_READ, serde_json::json!({"token":lead_token})).await;
                let inbox: InboxReadResult = serde_json::from_value(response["result"].clone()).unwrap();
                if let Some(item) = inbox.items.iter().find(|item| item.body.starts_with(id)) {
                    assert_eq!(item.body, expected);
                    let summary = inbox.wave_summary.expect("resumo ao concluir a onda");
                    assert_eq!(summary.pending, 0);
                    let task = &summary.tasks[0];
                    assert_eq!(task.task_id, task_id);
                    assert_eq!(task.commit.as_deref(), Some(commit.as_str()));
                    assert_eq!(task.checks_passed, Some(true));
                    assert!(!task.incomplete_history);
                    assert!(task.checks_count.is_some());
                    assert!(task.guardrail.is_none());
                    assert_eq!(task.untrusted_goal.as_deref(), Some("g"));
                    if id=="T-NO-MAIN" {
                        let continued = rpc.call(METHOD_AGENT_STATUS, serde_json::json!({
                            "token":lead_token,"summary":true,"offset":3
                        })).await;
                        assert!(continued["result"].get("sessions").is_none());
                        let page = &continued["result"]["wave_summary"];
                        assert_eq!(page["total"],4);
                        assert_eq!(page["tasks"][0]["task_id"],"T-OMITTED");
                        assert!(page["next_offset"].is_null());
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let prompt = fs::read_to_string(reviewer_script.with_extension("prompt")).unwrap();
            assert!(prompt.contains(&format!("+// entrega {id}")), "{id}: {prompt}");
            assert!(!prompt.contains("lead.txt"), "{id}: {prompt}");
            assert!(prompt.contains(&start), "{id}: {prompt}");
            assert_eq!(task_json["base_ref"], start, "{id}");
            daemon
                .sessions()
                .kill(&spawned.session_id, Some(100))
                .await
                .unwrap();
        }
        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

/// O commit de origem pode existir só numa ref remota (merge feito no GitHub): ele não é entrega
/// do worker. Um commit feito depois é.
#[tokio::test]
async fn idle_worker_does_not_deliver_the_commit_it_started_from() {
    check_idle_worker_delivery(false).await;
}

#[tokio::test]
async fn idle_worker_does_not_deliver_a_new_commit_with_the_base_tree() {
    check_idle_worker_delivery(true).await;
}

async fn check_idle_worker_delivery(empty_commit: bool) {
    tokio::time::timeout(Duration::from_secs(40), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();
        init_git_repo(repo);
        let script = repo.join("agent_fake.sh");
        fs::write(
            &script,
            "#!/bin/sh\nprintf %s \"$OCTRYX_SESSION_TOKEN\" > \"${TOK_OUT:-.octryx/token}\"\necho pronto\nwhile [ ! -e .octryx/go ]; do sleep 0.1; done\necho fim\nsleep 60\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOK_OUT\"]\n",
                script.display()
            ),
        )
        .unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "--quiet", "-m", "config"]);
        let base = git_in(
            repo,
            &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "merge no remoto"],
        );
        git_in(repo, &["update-ref", "refs/remotes/origin/main", &base]);

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let reviewer_script = out_tmp.path().join("reviewer.sh");
        write_stub_approver_script(&reviewer_script);
        daemon
            .sessions()
            .set_reviewer_adapter_override(Arc::new(StubApproveReviewerAdapter(reviewer_script)));
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let lead_token_path = out_tmp.path().join("lead.tok");
        let lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "fake", "role": "lead", "workdir": repo,
                    "session_id": "lead-remote-base",
                    "env": {"PATH": std::env::var("PATH").unwrap_or_default(),
                            "TOK_OUT": lead_token_path},
                    "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(lead.get("error").is_none(), "{lead:?}");
        let lead_token = wait_for_file(&lead_token_path).await;
        let created = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({"token": lead_token, "task": {
                    "id": "T-REMOTE", "goal": "g", "acceptance": ["a"],
                    "allowed_paths": ["src/**"], "base_ref": "origin/main",
                }}),
            )
            .await;
        assert!(created.get("error").is_none(), "{created:?}");
        // O worker herda `TOK_OUT` do lead: o próximo token aparece no mesmo arquivo.
        fs::write(&lead_token_path, "").unwrap();
        let spawned = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({"token": lead_token, "profile": "fake", "task_id": "T-REMOTE"}),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");
        let spawned: AgentSpawnResult = serde_json::from_value(spawned["result"].clone()).unwrap();
        assert_eq!(git_in(&spawned.worktree, &["rev-parse", "HEAD"]), base);
        let worker_token = wait_for_file(&lead_token_path).await;
        let task_id = TaskId::new("T-REMOTE").unwrap();
        let before = daemon.bus().get_task_state(&task_id).await.unwrap().unwrap();
        let empty = rpc.call(METHOD_TASK_SIGNAL, serde_json::json!({
            "token": worker_token, "signal": {"kind": "submitted", "commit": "HEAD"}
        })).await;
        assert_eq!(empty["error"]["code"], -32602, "{empty:?}");
        let after = daemon.bus().get_task_state(&task_id).await.unwrap().unwrap();
        assert_eq!(after.status, TaskStatus::InProgress);
        assert_eq!(after.round, before.round);

        if empty_commit {
            git_in(&spawned.worktree, &["commit", "--quiet", "--allow-empty", "-m", "vazio"]);
            assert_ne!(git_in(&spawned.worktree, &["rev-parse", "HEAD"]), base);
        }

        let submitted = async || -> Vec<String> {
            daemon
                .bus()
                .list(
                    &SubjectFilter::parse("tasks.T-REMOTE.submitted").unwrap(),
                    Some(1),
                    10,
                )
                .await
                .unwrap()
                .iter()
                .map(|e| e.event.payload["commit"].as_str().unwrap().to_string())
                .collect()
        };
        let idle = SubjectFilter::parse(&format!("agents.{}.state_changed", spawned.session_id))
            .unwrap();
        while !daemon
            .bus()
            .list(&idle, Some(1), 20)
            .await
            .unwrap()
            .iter()
            .any(|e| e.event.payload["change"]["state"]["state"] == "idle")
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // A checagem automática roda 3 s depois de o worker ficar ocioso.
        tokio::time::sleep(Duration::from_millis(4500)).await;
        assert_eq!(submitted().await, Vec::<String>::new());

        fs::write(spawned.worktree.join("src/lib.rs"), "// entrega\n").unwrap();
        git_in(&spawned.worktree, &["commit", "--quiet", "-am", "entrega"]);
        let head = git_in(&spawned.worktree, &["rev-parse", "HEAD"]);
        fs::write(spawned.worktree.join(".octryx/go"), "").unwrap();
        while submitted().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(submitted().await, [head]);
        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

async fn entrega_repetida_em(status: TaskStatus, diferente: bool) {
    let data = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);
    let agent = repo.join("agent.sh");
    fs::write(&agent, "#!/bin/sh\nprintf %s \"$OCTRYX_SESSION_TOKEN\" > \"${TOK_OUT:-.octryx/token}\"\nsleep 60\n").unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(repo.join("octryx.toml"), format!("[notify]\ncommand = []\n[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOK_OUT\", \"HOME\"]\n", agent.display())).unwrap();
    let reviewer = data.path().join("reviewer.sh");
    fs::write(
        &reviewer,
        "#!/bin/sh\nsleep 10\necho '{\"verdict\":\"approved\",\"summary\":\"ok\",\"items\":[]}'\n",
    )
    .unwrap();
    fs::set_permissions(&reviewer, fs::Permissions::from_mode(0o755)).unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    daemon
        .sessions()
        .set_reviewer_adapter_override(Arc::new(StubApproveReviewerAdapter(reviewer)));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let token_path = data.path().join("lead.token");
    let lead = rpc.call(METHOD_SESSION_SPAWN, serde_json::json!({"profile":"fake", "role":"lead", "workdir":repo, "session_id":"lead-c2", "env":{"PATH":std::env::var("PATH").unwrap_or_default(),"HOME":data.path(),"TOK_OUT":token_path},"cols":80,"rows":24})).await;
    assert!(lead.get("error").is_none(), "{lead:?}");
    let token = wait_for_file(&token_path).await;
    let checks = if status == TaskStatus::Checking {
        vec!["sleep 10"]
    } else {
        vec![]
    };
    let created = rpc.call(METHOD_AGENT_TASK_CREATE, serde_json::json!({"token":token,"task":{"id":"T-C2","goal":"teste","acceptance":["ok"],"allowed_paths":["src/**"],"checks":checks}})).await;
    assert!(created.get("error").is_none(), "{created:?}");
    // O worker herda `TOK_OUT` do lead.
    fs::write(&token_path, "").unwrap();
    let spawn = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({"token":token,"profile":"fake","task_id":"T-C2"}),
        )
        .await;
    let worker: AgentSpawnResult = serde_json::from_value(spawn["result"].clone()).unwrap();
    let worker_token = wait_for_file(&token_path).await;
    let base = git_in(&worker.worktree, &["rev-parse", "HEAD"]);
    fs::write(worker.worktree.join("src/lib.rs"), "// entrega\n").unwrap();
    git_in(&worker.worktree, &["commit", "--quiet", "-am", "entrega"]);
    let commit = git_in(&worker.worktree, &["rev-parse", "HEAD"]);
    let request = |commit: &str| serde_json::json!({"token":worker_token,"signal":{"kind":"submitted","commit":commit}});
    let first = rpc.call(METHOD_TASK_SIGNAL, request(&commit)).await;
    assert!(first.get("error").is_none(), "{first:?}");
    let id = TaskId::new("T-C2").unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if daemon
                .bus()
                .get_task_state(&id)
                .await
                .unwrap()
                .unwrap()
                .status
                == status
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let before = daemon.bus().get_task_state(&id).await.unwrap().unwrap();
    let again = rpc
        .call(
            METHOD_TASK_SIGNAL,
            request(if diferente { &base } else { &commit }),
        )
        .await;
    if diferente {
        assert!(again.get("error").is_some(), "{again:?}");
    } else {
        assert_eq!(again["result"]["already_received"], true);
        assert_eq!(again["result"]["round"], before.round);
        assert_eq!(
            again["result"]["status"],
            serde_json::to_value(status).unwrap()
        );
    }
    let events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-C2.submitted").unwrap(),
            Some(1),
            20,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    let checking = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-C2.checking").unwrap(),
            Some(1),
            20,
        )
        .await
        .unwrap();
    assert_eq!(checking.len(), 1);
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn entrega_repetida_durante_checks() {
    entrega_repetida_em(TaskStatus::Checking, false).await;
}
#[tokio::test]
async fn entrega_repetida_durante_revisao() {
    entrega_repetida_em(TaskStatus::Reviewing, false).await;
}
#[tokio::test]
async fn entrega_diferente_durante_checks_recusada() {
    entrega_repetida_em(TaskStatus::Checking, true).await;
}

/// E2 (A19): atualização da base da task pelo lead após merge da branch do lead.
#[tokio::test]
async fn update_task_base_corrige_escopo_e_valida_regras() {
    tokio::time::timeout(Duration::from_secs(60), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();
        init_git_repo(repo);

        let script = repo.join("agent_fake.sh");
        fs::write(
            &script,
            "#!/bin/sh\nprintf %s \"$OCTRYX_SESSION_TOKEN\" > \"${TOK_OUT:-.octryx/token}\"\nsleep 60\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"none\"\n\n[agents.lead]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TOK_OUT\"]\n\n[agents.worker]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TOK_OUT\"]\n",
                script.display()
            ),
        )
        .unwrap();
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "--quiet", "-m", "config"]);

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let reviewer_script = out_tmp.path().join("reviewer.sh");
        write_stub_approver_script(&reviewer_script);
        daemon
            .sessions()
            .set_reviewer_adapter_override(Arc::new(StubApproveReviewerAdapter(
                reviewer_script,
            )));
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let tok_path = out_tmp.path().join("agent.tok");
        let lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead", "role": "lead", "workdir": repo,
                    "session_id": "lead-e2",
                    "env": {
                        "PATH": std::env::var("PATH").unwrap_or_default(),
                        "HOME": data_dir.path(),
                        "TOK_OUT": tok_path,
                    },
                    "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(lead.get("error").is_none(), "{lead:?}");
        let lead_token = wait_for_file(&tok_path).await;

        // Task criada sem worker ainda: status inválido (CREATED).
        let created_idle = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_token,
                    "task": {
                        "id": "T-E2-CREATED",
                        "goal": "status invalido",
                        "acceptance": ["ok"],
                        "allowed_paths": ["src/**"],
                    }
                }),
            )
            .await;
        assert!(created_idle.get("error").is_none(), "{created_idle:?}");
        let bad_created = rpc
            .call(
                METHOD_AGENT_TASK_UPDATE_BASE,
                serde_json::json!({
                    "token": lead_token,
                    "task_id": "T-E2-CREATED",
                    "base_ref": "HEAD",
                }),
            )
            .await;
        assert!(bad_created.get("error").is_some(), "{bad_created:?}");
        assert!(
            bad_created["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("Created"),
            "{bad_created:?}"
        );

        // Task principal com worker.
        let created = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_token,
                    "task": {
                        "id": "T-E2",
                        "goal": "atualizar base apos merge",
                        "acceptance": ["ok"],
                        "allowed_paths": ["src/**"],
                    }
                }),
            )
            .await;
        assert!(created.get("error").is_none(), "{created:?}");
        fs::write(&tok_path, "").unwrap();
        let spawned = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_token,
                    "profile": "worker",
                    "task_id": "T-E2",
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");
        let spawned: AgentSpawnResult =
            serde_json::from_value(spawned["result"].clone()).unwrap();
        let worker_token = wait_for_file(&tok_path).await;
        let tid = TaskId::new("T-E2").unwrap();
        let old_base = daemon
            .bus()
            .get_task_state(&tid)
            .await
            .unwrap()
            .unwrap()
            .base_commit
            .unwrap();

        // Worker chamando a tool é recusado.
        let worker_denied = rpc
            .call(
                METHOD_AGENT_TASK_UPDATE_BASE,
                serde_json::json!({
                    "token": worker_token,
                    "task_id": "T-E2",
                    "base_ref": "HEAD",
                }),
            )
            .await;
        assert_eq!(worker_denied["error"]["code"], ERR_FORBIDDEN, "{worker_denied:?}");

        // Lead faz um commit fora do allowed_paths do worker.
        let lead_branch = git_in(repo, &["symbolic-ref", "--short", "HEAD"]);
        fs::write(repo.join("README.md"), "mudanca do lead\n").unwrap();
        git_in(repo, &["add", "README.md"]);
        git_in(repo, &["commit", "--quiet", "-m", "lead avancou"]);
        let lead_commit = git_in(repo, &["rev-parse", "HEAD"]);

        // Antes do worker incorporar o commit do lead, ele não é ancestral -> recusado.
        let not_ancestor = rpc
            .call(
                METHOD_AGENT_TASK_UPDATE_BASE,
                serde_json::json!({
                    "token": lead_token,
                    "task_id": "T-E2",
                    "base_ref": lead_branch,
                }),
            )
            .await;
        assert!(not_ancestor.get("error").is_some(), "{not_ancestor:?}");
        assert!(
            not_ancestor["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("ancestral"),
            "{not_ancestor:?}"
        );

        // Worker commita trabalho próprio em src/lib.rs.
        fs::write(spawned.worktree.join("src/lib.rs"), "// trabalho worker\n").unwrap();
        git_in(&spawned.worktree, &["commit", "--quiet", "-am", "worker"]);
        let worker_commit = git_in(&spawned.worktree, &["rev-parse", "HEAD"]);

        // Commit do próprio worker (alcançável só pela branch do worker) -> recusado.
        let worker_own = rpc
            .call(
                METHOD_AGENT_TASK_UPDATE_BASE,
                serde_json::json!({
                    "token": lead_token,
                    "task_id": "T-E2",
                    "base_ref": worker_commit,
                }),
            )
            .await;
        assert!(worker_own.get("error").is_some(), "{worker_own:?}");
        assert!(
            worker_own["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("worker"),
            "{worker_own:?}"
        );

        // Worker faz merge da branch do lead no próprio worktree.
        git_in(
            &spawned.worktree,
            &["merge", "--quiet", "--no-edit", &lead_branch],
        );
        let merge_commit = git_in(&spawned.worktree, &["rev-parse", "HEAD"]);

        // Sem atualizar a base, a entrega falha por violação de escopo (README.md).
        let sig1 = rpc
            .call(
                METHOD_TASK_SIGNAL,
                serde_json::json!({
                    "token": worker_token,
                    "signal": { "kind": "submitted", "commit": merge_commit },
                }),
            )
            .await;
        assert!(sig1.get("error").is_none(), "{sig1:?}");
        // Após checks.failed, o Octryx retoma automaticamente para IN_PROGRESS (rodada 2).
        let round2_state = match tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
                if st.status == TaskStatus::InProgress && st.round == 2 {
                    break st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        {
            Ok(st) => st,
            Err(_) => {
                let st = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
                let evs = daemon
                    .bus()
                    .list(
                        &SubjectFilter::parse("tasks.T-E2.*").unwrap(),
                        Some(1),
                        50,
                    )
                    .await
                    .unwrap();
                let checks = daemon
                    .bus()
                    .list(
                        &SubjectFilter::parse("tasks.T-E2.checks.*").unwrap(),
                        Some(1),
                        50,
                    )
                    .await
                    .unwrap();
                panic!("timeout esperando IN_PROGRESS rodada 2; state={st:?} evs={evs:?} checks={checks:?}");
            }
        };
        let checks_failed = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.T-E2.checks.failed").unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap();
        assert!(
            checks_failed[0]
                .event
                .payload
                .to_string()
                .contains("README.md"),
            "esperava violação de escopo com README.md: {:?}",
            checks_failed[0].event.payload
        );

        // Agora o lead atualiza a base (em IN_PROGRESS, rodada 2).
        let updated_rpc = rpc
            .call(
                METHOD_AGENT_TASK_UPDATE_BASE,
                serde_json::json!({
                    "token": lead_token,
                    "task_id": "T-E2",
                    "base_ref": lead_branch,
                }),
            )
            .await;
        assert!(updated_rpc.get("error").is_none(), "{updated_rpc:?}");
        assert_eq!(updated_rpc["result"]["previous_base_commit"], old_base);
        assert_eq!(updated_rpc["result"]["base_commit"], lead_commit);

        // Status e rodada não mudam.
        let after_update = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
        assert_eq!(after_update.status, round2_state.status);
        assert_eq!(after_update.round, round2_state.round);
        assert_eq!(after_update.rounds_total, round2_state.rounds_total);
        assert_eq!(
            after_update.base_commit.as_deref(),
            Some(lead_commit.as_str())
        );

        // Evento tasks.<id>.base_updated publicado com base anterior, nova e quem pediu.
        let base_events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.T-E2.base_updated").unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap();
        assert_eq!(base_events.len(), 1);
        let payload = &base_events[0].event.payload;
        assert_eq!(payload["previous_base_commit"], old_base);
        assert_eq!(payload["base_commit"], lead_commit);
        assert_eq!(payload["requested_by"], "lead-e2");

        // .octryx/task.json do worktree foi atualizado.
        let task_json: Value = serde_json::from_str(
            &fs::read_to_string(spawned.worktree.join(".octryx/task.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(task_json["base_ref"], lead_commit);

        // Worker recebeu mensagem do runtime.
        let inbox = rpc
            .call(METHOD_INBOX_READ, serde_json::json!({ "token": worker_token }))
            .await;
        let inbox: InboxReadResult = serde_json::from_value(inbox["result"].clone()).unwrap();
        let notice = inbox
            .items
            .iter()
            .find(|item| item.runtime_instruction && item.body.contains(&lead_commit))
            .expect("worker não recebeu aviso do runtime sobre base atualizada");
        assert!(notice.body.contains(&old_base), "{notice:?}");

        // Rebuild da projeção do log produz o mesmo estado (base_commit, status, rodada e revisão).
        daemon.bus().recover_task_projections(true).await.unwrap();
        let rebuilt = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
        assert_eq!(rebuilt.task_id, after_update.task_id);
        assert_eq!(rebuilt.run_id, after_update.run_id);
        assert_eq!(rebuilt.status, after_update.status);
        assert_eq!(rebuilt.round, after_update.round);
        assert_eq!(rebuilt.rounds_total, after_update.rounds_total);
        assert_eq!(rebuilt.assignee, after_update.assignee);
        assert_eq!(rebuilt.revision, after_update.revision);
        assert_eq!(rebuilt.created_at, after_update.created_at);
        assert_eq!(rebuilt.updated_at, after_update.updated_at);
        assert_eq!(rebuilt.contract, after_update.contract);
        assert_eq!(rebuilt.base_commit, after_update.base_commit);

        // Novo commit do worker dentro do escopo agora passa (sem README.md no diff).
        fs::write(spawned.worktree.join("src/lib.rs"), "// trabalho final\n").unwrap();
        git_in(&spawned.worktree, &["commit", "--quiet", "-am", "final"]);
        let final_commit = git_in(&spawned.worktree, &["rev-parse", "HEAD"]);
        let sig2 = rpc
            .call(
                METHOD_TASK_SIGNAL,
                serde_json::json!({
                    "token": worker_token,
                    "signal": { "kind": "submitted", "commit": final_commit },
                }),
            )
            .await;
        assert!(sig2.get("error").is_none(), "{sig2:?}");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let st = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
                if st.status == TaskStatus::Approved {
                    break;
                }
                assert_ne!(
                    st.status,
                    TaskStatus::ChangesRequested,
                    "esperava APPROVED após update_task_base"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();

        // Em APPROVED, atualizar a base é recusado.
        let bad_approved = rpc
            .call(
                METHOD_AGENT_TASK_UPDATE_BASE,
                serde_json::json!({
                    "token": lead_token,
                    "task_id": "T-E2",
                    "base_ref": lead_branch,
                }),
            )
            .await;
        assert!(bad_approved.get("error").is_some(), "{bad_approved:?}");
        assert!(
            bad_approved["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("Approved"),
            "{bad_approved:?}"
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout em update_task_base_corrige_escopo_e_valida_regras");
}

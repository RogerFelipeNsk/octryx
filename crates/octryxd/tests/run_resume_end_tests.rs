use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use octryx_adapters::{
    Adapter, AdapterError, HookEvent, PlannedFile, SessionSpec, SpawnPlan, StateDetector,
    TrustEntry, VersionCheck, adapter_for_harness,
};
use octryx_bus::{Clock, EventBus, SqliteBus};
use octryx_core::api::{
    AgentSpawnResult, InboxReadResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE,
    METHOD_EVENTS_WAIT, METHOD_HOOK_REPORT, METHOD_INBOX_ACK, METHOD_INBOX_READ, METHOD_MSG_REPLY,
    METHOD_MSG_SEND, METHOD_RUN_END, METHOD_RUN_GET, METHOD_RUN_PAUSE, METHOD_RUN_RESUME,
    METHOD_SESSION_SPAWN, METHOD_TASK_SIGNAL, RunResumeParams, RunResumeResult, RunStatus,
    SessionSpawnParams,
};
use octryx_core::{
    OscSequence, ScreenView, SessionId, SessionRole, SessionState, StartupDialog, StateChange,
    StateSource, SubjectFilter, TaskId, TaskStatus,
};
use octryxd::{DaemonConfig, SessionService, start_daemon};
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

async fn wait_for_file_contains(path: &Path, needle: &str) -> String {
    for _ in 0..250 {
        if let Ok(text) = fs::read_to_string(path)
            && text.contains(needle)
        {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let last = fs::read_to_string(path).unwrap_or_default();
    panic!(
        "arquivo {} não conteve {:?} a tempo; conteúdo atual: {:?}",
        path.display(),
        needle,
        last
    );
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

argv_out = os.environ.get("{prefix}_ARGV_OUT", "")
if argv_out:
    with open(argv_out, "w") as f:
        json.dump(sys.argv[1:], f)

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

input_log = os.environ.get("{prefix}_INPUT_LOG", "")
handoff_done = False

while True:
    line = sys.stdin.readline()
    if not line:
        break
    if input_log:
        with open(input_log, "a") as f:
            f.write(line)
            f.flush()
    if os.environ.get("{prefix}_AUTO_HANDOFF") == "1" and not handoff_done and "[octryx]" in line and "Use read_inbox" in line:
        inbox = rpc_call("inbox.read", {{"token": tok, "max": 10}})
        items = inbox.get("result", {{}}).get("items", [])
        for item in items:
            if "handoff" in item.get("body", "").lower():
                rpc_call("inbox.ack", {{"token": tok, "message_ids": [item["message_id"]]}})
                os.makedirs(".octryx", exist_ok=True)
                with open(".octryx/handoff.md", "w") as hf:
                    hf.write("# Handoff {prefix}\nTrabalho salvo para retomada.\n")
                rpc_call("agent.handoff_done", {{"token": tok, "path": ".octryx/handoff.md"}})
                handoff_done = True
                break
"##,
        prefix = role_env_prefix
    );
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct FakeApprovedReviewer {
    script_path: PathBuf,
}

impl FakeApprovedReviewer {
    fn write_script(dir: &Path) -> PathBuf {
        let p = dir.join("fake_reviewer.py");
        fs::write(
            &p,
            r##"#!/usr/bin/env python3
import json
print(json.dumps({
    "verdict": "approved",
    "summary": "Entrega aprovada após retomada.",
    "items": []
}))
"##,
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p
    }
}

struct DummyDetector;
impl StateDetector for DummyDetector {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }
    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }
    fn on_screen(&mut self, _screen: &dyn ScreenView) -> Option<StateChange> {
        None
    }
    fn on_hook(&mut self, _event: &HookEvent) -> Option<StateChange> {
        None
    }
    fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
        None
    }
    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        Some(StateChange {
            state: SessionState::Exited { code },
            source: StateSource::Process,
            detail: "exit".to_string(),
        })
    }
    fn on_startup_screen(&mut self, _screen: &dyn ScreenView) -> Option<StartupDialog> {
        None
    }
}

impl Adapter for FakeApprovedReviewer {
    fn id(&self) -> &str {
        "fake-reviewer"
    }
    fn prepare(&self, _spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        unreachable!("reviewer is oneshot only")
    }
    fn detector(&self, _spec: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(DummyDetector)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare("1.0.0", output)
    }
    fn oneshot_plan(
        &self,
        _spec: &SessionSpec,
        _prompt: &str,
        _verdict_schema_json: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        Ok(SpawnPlan {
            program: self.script_path.display().to_string(),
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

struct NativeResumeTestAdapter {
    script: PathBuf,
}

impl StateDetector for NativeResumeTestAdapter {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }
    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }
    fn on_screen(&mut self, _screen: &dyn ScreenView) -> Option<StateChange> {
        None
    }
    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange> {
        match event.name.as_str() {
            "SessionStart" | "Stop" => Some(StateChange {
                state: SessionState::Idle,
                source: StateSource::Hook,
                detail: event.name.clone(),
            }),
            "UserPromptSubmit" => Some(StateChange {
                state: SessionState::Busy,
                source: StateSource::Hook,
                detail: event.name.clone(),
            }),
            _ => None,
        }
    }
    fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
        None
    }
    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        Some(StateChange {
            state: SessionState::Exited { code },
            source: StateSource::Process,
            detail: "exit".to_string(),
        })
    }
    fn on_startup_screen(&mut self, _screen: &dyn ScreenView) -> Option<StartupDialog> {
        None
    }
}

impl Adapter for NativeResumeTestAdapter {
    fn id(&self) -> &str {
        "native-test"
    }
    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        let mut args = vec!["--flag-base".to_string()];
        args.extend(spec.extra_args.iter().cloned());
        Ok(SpawnPlan {
            program: self.script.display().to_string(),
            args,
            env: BTreeMap::new(),
            files: Vec::<PlannedFile>::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn detector(&self, _spec: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(NativeResumeTestAdapter {
            script: self.script.clone(),
        })
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare("1.0.0", output)
    }
    fn resume_args(&self, native_session_id: &str) -> Option<Vec<String>> {
        Some(vec![
            "--resume-native".to_string(),
            native_session_id.to_string(),
        ])
    }
}

struct TrustRunAdapter {
    script: PathBuf,
    trust_file: PathBuf,
    modal_count_file: PathBuf,
    launch_count_file: PathBuf,
}

struct TrustRunDetector;

impl StateDetector for TrustRunDetector {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }
    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }
    fn on_screen(&mut self, _screen: &dyn ScreenView) -> Option<StateChange> {
        None
    }
    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange> {
        matches!(event.name.as_str(), "SessionStart" | "Stop").then(|| StateChange {
            state: SessionState::Idle,
            source: StateSource::Hook,
            detail: event.name.clone(),
        })
    }
    fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
        None
    }
    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        Some(StateChange {
            state: SessionState::Exited { code },
            source: StateSource::Process,
            detail: "exit".to_string(),
        })
    }
    fn on_startup_screen(&mut self, _screen: &dyn ScreenView) -> Option<StartupDialog> {
        None
    }
}

impl Adapter for TrustRunAdapter {
    fn id(&self) -> &str {
        "codex"
    }
    fn prepare(&self, _spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        let mut env = BTreeMap::new();
        env.insert(
            "TRUST_FILE".to_string(),
            self.trust_file.display().to_string(),
        );
        env.insert(
            "MODAL_COUNT_FILE".to_string(),
            self.modal_count_file.display().to_string(),
        );
        env.insert(
            "LAUNCH_COUNT_FILE".to_string(),
            self.launch_count_file.display().to_string(),
        );
        Ok(SpawnPlan {
            program: self.script.display().to_string(),
            args: Vec::new(),
            env,
            files: Vec::<PlannedFile>::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn detector(&self, _spec: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(TrustRunDetector)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare("1.0.0", output)
    }
    fn trust_entries(&self, spec: &SessionSpec) -> Vec<TrustEntry> {
        vec![TrustEntry {
            config_file: self.trust_file.clone(),
            key: spec.workdir.display().to_string(),
        }]
    }
    fn trust_entry_exists(&self, entry: &TrustEntry) -> Result<bool, AdapterError> {
        adapter_for_harness("codex")
            .expect("adapter Codex")
            .trust_entry_exists(entry)
    }
    fn forget_trust(&self, entry: &TrustEntry) -> Result<(), AdapterError> {
        adapter_for_harness("codex")
            .expect("adapter Codex")
            .forget_trust(entry)
    }
}

#[tokio::test]
async fn trust_entry_survives_run_pause_resume_and_is_removed_on_end() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo_canonical = repo_tmp.path().canonicalize().unwrap();
        let repo = repo_canonical.as_path();
        let config_dir = data_dir.path().join("temporary-codex-home");
        fs::create_dir_all(&config_dir).unwrap();
        let trust_file = config_dir.join("config.toml");
        let modal_count_file = data_dir.path().join("modal-count");
        let launch_count_file = data_dir.path().join("launch-count");
        let script = repo.join("fake-codex.py");
        fs::write(
            &script,
            r##"#!/usr/bin/env python3
import json, os, pathlib, sys
config = pathlib.Path(os.environ["TRUST_FILE"])
key = os.getcwd()
count = pathlib.Path(os.environ["MODAL_COUNT_FILE"])
launch_count = pathlib.Path(os.environ["LAUNCH_COUNT_FILE"])
text = config.read_text() if config.exists() else ""
header = "[projects." + json.dumps(key) + "]"
if header not in text or "trust_level" not in text.split(header, 1)[1].split("[projects.", 1)[0]:
    previous = int(count.read_text()) if count.exists() else 0
    count.write_text(str(previous + 1))
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(text.rstrip() + "\n\n" + header + "\ntrust_level = \"trusted\"\n")
launch_count.write_text(str(int(launch_count.read_text()) + 1) if launch_count.exists() else "1")
print("ready", flush=True)
while sys.stdin.readline():
    pass
"##,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let toml = format!(
            "[pause]\ngrace_seconds = 0\n\n[agents.lead_fake]\ncommand = \"{}\"\nadapter = \"codex\"\nenv_allow = []\n\n[notify]\ncommand = []\n",
            script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let script_for_factory = script.clone();
        let trust_for_factory = trust_file.clone();
        let modal_for_factory = modal_count_file.clone();
        let launch_for_factory = launch_count_file.clone();
        let script_for_restart = script.clone();
        let trust_for_restart = trust_file.clone();
        let modal_for_restart = modal_count_file.clone();
        let launch_for_restart = launch_count_file.clone();
        daemon.sessions().set_profile_adapter_override(
            "lead_fake",
            Arc::new(move || {
                Box::new(TrustRunAdapter {
                    script: script_for_restart.clone(),
                    trust_file: trust_for_restart.clone(),
                    modal_count_file: modal_for_restart.clone(),
                    launch_count_file: launch_for_restart.clone(),
                })
            }),
        );

        let run_id = "run-lead-trust";
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let spawned = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead_fake",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-trust",
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "spawn: {spawned:?}");
        for _ in 0..100 {
            if fs::read_to_string(&modal_count_file).ok().as_deref() == Some("1")
                && fs::read_to_string(&launch_count_file).ok().as_deref() == Some("1")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(fs::read_to_string(&modal_count_file).unwrap(), "1");
        assert!(trust_file.exists());

        let pause = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": run_id, "reason": "user_pause" }),
            )
            .await;
        assert!(pause.get("error").is_none(), "pause: {pause:?}");
        let registry = data_dir.path().join("trust-cleanup/lead-trust.json");
        let records: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        assert_eq!(records[0]["run_id"], run_id);
        assert_eq!(records[0]["config_file"], trust_file.display().to_string());
        assert_eq!(records[0]["key"], repo.display().to_string());
        assert!(fs::read_to_string(&trust_file)
            .unwrap()
            .contains("trust_level"));

        drop(rpc);
        daemon.shutdown().await.unwrap();
        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        daemon.sessions().set_profile_adapter_override(
            "lead_fake",
            Arc::new(move || {
                Box::new(TrustRunAdapter {
                    script: script_for_factory.clone(),
                    trust_file: trust_for_factory.clone(),
                    modal_count_file: modal_for_factory.clone(),
                    launch_count_file: launch_for_factory.clone(),
                })
            }),
        );
        assert!(registry.exists(), "restart limpou confiança da run PAUSED");
        assert!(fs::read_to_string(&trust_file)
            .unwrap()
            .contains("trust_level"));

        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let resume = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": run_id,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(resume.get("error").is_none(), "resume: {resume:?}");
        assert_ne!(resume["result"]["lead_session_id"], "lead-trust");
        for _ in 0..100 {
            if fs::read_to_string(&launch_count_file).ok().as_deref() == Some("2") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(fs::read_to_string(&launch_count_file).unwrap(), "2");
        assert_eq!(fs::read_to_string(&modal_count_file).unwrap(), "1");
        assert!(registry.exists(), "retomada descartou o registro da run");

        let ended = rpc
            .call(METHOD_RUN_END, serde_json::json!({ "run_id": run_id }))
            .await;
        assert!(ended.get("error").is_none(), "end: {ended:?}");
        assert!(!registry.exists(), "registro de trust não removido no end");
        let trust = fs::read_to_string(&trust_file).unwrap();
        assert!(!trust.contains("trust_level"), "trust não removido: {trust}");
        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pause_mid_round_then_resume_redelivers_inbox_keeps_worktree_and_reaches_approved() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        let reviewer_script = FakeApprovedReviewer::write_script(repo);
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");

        let toml = format!(
            r#"[notify]
command = []

[policy]
lead_sandbox = "none"
worker_sandbox = "none"

[pause]
grace_seconds = 5

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_ARGV_OUT", "LEAD_INPUT_LOG", "LEAD_AUTO_HANDOFF", "WORKER_TOK_OUT", "WORKER_ARGV_OUT", "WORKER_INPUT_LOG", "WORKER_AUTO_HANDOFF"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_ARGV_OUT", "WORKER_INPUT_LOG", "WORKER_AUTO_HANDOFF"]
"#,
            lead_script.display(),
            worker_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;
        fs::write(repo.join("AGENTS.md"), "Altere somente o componente autorizado.\ncargo test").unwrap();
        fs::write(repo.join("README.md"), "Projeto de teste\ncargo test").unwrap();
        git_in(repo, &["add", "AGENTS.md", "README.md"]).await;
        git_in(repo, &["commit", "--quiet", "-m", "Guide for workers"]).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        daemon
            .sessions()
            .set_reviewer_adapter_override(Arc::new(FakeApprovedReviewer {
                script_path: reviewer_script,
            }));

        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let lead_tok_file = data_dir.path().join("lead.tok");
        let lead_input_log = data_dir.path().join("lead.log");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let worker_input_log = out_tmp.path().join("worker.log");
        let lead_argv_file = data_dir.path().join("lead.argv");
        let worker_argv_file = out_tmp.path().join("worker.argv");
        let path_env = std::env::var("PATH").unwrap_or_default();

        let env_map = serde_json::json!({
            "PATH": path_env,
            "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
            "LEAD_INPUT_LOG": lead_input_log.display().to_string(),
            "LEAD_AUTO_HANDOFF": "1",
            "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
            "WORKER_INPUT_LOG": worker_input_log.display().to_string(),
            "WORKER_AUTO_HANDOFF": "1",
            "LEAD_ARGV_OUT": lead_argv_file.display().to_string(),
            "WORKER_ARGV_OUT": worker_argv_file.display().to_string(),
        });

        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-a2",
                "env": env_map,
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
                    "id": "TASK-A2-1",
                    "delivery": {"id":"orders", "resources": ["db:orders"]},
                    "goal": "Implementar feature completa após retomada",
                    "acceptance": ["Arquivo criado e validado"],
                    "allowed_paths": ["src/**"],
                    "checks": ["test -f src/ok.txt"],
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
                    "task_id": "TASK-A2-1",
                }),
            )
            .await;
        assert!(ws_resp.get("error").is_none(), "{ws_resp}");
        let worker_spawned: AgentSpawnResult =
            serde_json::from_value(ws_resp["result"].clone()).unwrap();
        let worker_tok = wait_for_file(&worker_tok_file).await;
        let antes = rpc.call("policy.show", serde_json::json!({"run_id":"run-lead-a2"})).await;
        assert_eq!(antes["result"]["diferencas"].as_array().unwrap().len(), 0);
        let invasao = out_tmp.path().join("notificacao-invasora");
        let alterado = toml.replace("command = []", &format!("command = [\"touch\", \"{}\"]", invasao.display())).replace("worker_sandbox = \"none\"", "worker_sandbox = \"none\"\ndeny_patterns = []\nask_patterns = []");
        fs::write(repo.join("octryx.toml"), alterado).unwrap();
        fs::write(worker_spawned.worktree.join("octryx.toml"), format!(
            "[policy]\nworker_sandbox = \"none\"\ndeny_patterns = []\nask_patterns = []\n[notify]\ncommand = [\"touch\", \"{}\"]\n", invasao.display()
        )).unwrap();

        let decisao = rpc.call(METHOD_HOOK_REPORT, serde_json::json!({
            "token": worker_tok, "harness": "claude-code", "event": "PreToolUse",
            "payload": {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "git push origin main"}}
        })).await;
        assert_eq!(decisao["result"]["decision"]["action"], "deny", "{decisao:?}");

        // Worker começa a trabalhar e cria alteração não-commitada no worktree.
        fs::create_dir_all(worker_spawned.worktree.join("src")).unwrap();
        fs::write(worker_spawned.worktree.join("src/ok.txt"), "parcial\n").unwrap();

        // Worker está Busy e recebe mensagem pendente do lead.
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
        rpc.call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": lead_tok,
                "to": worker_spawned.session_id.as_str(),
                "kind": "info",
                "body": "INSTRUCAO_PENDENTE_ANTES_PAUSA",
            }),
        )
        .await;
        let ask=rpc.call(METHOD_MSG_SEND,serde_json::json!({
            "token":lead_tok,"to":worker_spawned.session_id.as_str(),"kind":"question","body":"ready?","expects_reply":true
        })).await;
        let question=ask["result"]["message_id"].as_str().unwrap();
        send_claude_hook(&mut rpc, &worker_tok, "Stop", serde_json::json!({})).await;

        let usage = rpc.call("session.usage", serde_json::json!({
            "session_id": "lead-a2",
            "usage": {
                "tokens": {"input": 123, "cached": 23, "output": 27},
                "credits_milli": 214
            }
        })).await;
        assert!(usage.get("error").is_none(), "{usage}");
        let delivery = serde_json::json!({"run_id": "run-lead-a2"});
        let before = rpc.call("run.delivery", delivery.clone()).await;
        assert_eq!(before["result"]["usage"]["uncached_tokens"], 127);
        assert_eq!(before["result"]["nodes"][0]["reserved"], true);
        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({
                    "run_id": "run-lead-a2",
                    "reason": "user_pause",
                }),
            )
            .await;
        assert!(pause_resp.get("error").is_none(), "pause: {pause_resp:?}");

        let paused_plan = rpc.call("run.delivery", delivery.clone()).await;
        assert_eq!(paused_plan["result"]["nodes"][0]["reserved"], true);
        assert_eq!(paused_plan["result"]["nodes"][0]["resources"][0], "db:orders");
        assert_eq!(paused_plan["result"]["usage"]["credits_milli"], 214);
        // Sessão nova sobe com `--session-id`; é esse id que a retomada tem de manter.
        let argv = |raw: String| serde_json::from_str::<Vec<String>>(&raw).unwrap();
        let value_of = |args: &[String], flag: &str| {
            args.windows(2)
                .find(|pair| pair[0] == flag)
                .map(|pair| pair[1].clone())
        };
        let mut native_ids = Vec::new();
        for file in [&lead_argv_file, &worker_argv_file] {
            let args = argv(wait_for_file(file).await);
            assert!(!args.iter().any(|arg| arg == "--resume"), "{args:?}");
            native_ids.push(value_of(&args, "--session-id").expect("--session-id"));
            fs::write(file, "").unwrap();
        }

        // Limpa arquivos de token/log antes da retomada para capturar os novos.
        fs::write(&lead_tok_file, "").unwrap();
        fs::write(&worker_tok_file, "").unwrap();
        fs::write(&worker_input_log, "").unwrap();

        let resume_resp = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-a2",
                    "env": env_map,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(resume_resp.get("error").is_none(), "resume: {resume_resp:?}");
        let resumed: RunResumeResult =
            serde_json::from_value(resume_resp["result"].clone()).unwrap();
        assert!(resumed.divergences.is_empty());
        assert_ne!(resumed.lead_session_id.as_str(), "lead-a2");
        assert_eq!(resumed.sessions.len(), 2);

        let new_lead_tok = wait_for_file(&lead_tok_file).await;
        let new_worker_tok = wait_for_file(&worker_tok_file).await;
        assert_ne!(new_worker_tok, worker_tok);

        let decisao = rpc.call(METHOD_HOOK_REPORT, serde_json::json!({
            "token": new_worker_tok, "harness": "claude-code", "event": "PreToolUse",
            "payload": {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "git push origin main"}}
        })).await;
        assert_eq!(decisao["result"]["decision"]["action"], "deny", "{decisao:?}");

        // Lead e worker Claude retomam só com `--resume <id>`, mantendo o id nativo.
        for ((file, native), session) in [&lead_argv_file, &worker_argv_file]
            .into_iter()
            .zip(&native_ids)
            .zip(&resumed.sessions)
        {
            let args = argv(wait_for_file(file).await);
            assert_eq!(value_of(&args, "--resume").as_ref(), Some(native));
            assert!(!args.iter().any(|arg| arg == "--session-id"), "{args:?}");
            assert!(!args.iter().any(|arg| arg == "--fork-session"), "{args:?}");
            let info = daemon.sessions().get(session).await.unwrap();
            assert_eq!(info.native_session_id.as_ref(), Some(native));
        }

        // Worktree intacto.
        assert_eq!(
            fs::read_to_string(worker_spawned.worktree.join("src/ok.txt")).unwrap(),
            "parcial\n"
        );

        // Mensagem pendente foi reentregue no inbox da nova sessão do worker.
        let inbox: InboxReadResult = serde_json::from_value(
            rpc.call(
                METHOD_INBOX_READ,
                serde_json::json!({ "token": new_worker_tok, "max": 10 }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(inbox.items.len(), 2);
        assert_eq!(inbox.items[0].body, "INSTRUCAO_PENDENTE_ANTES_PAUSA");
        let delivered=inbox.items[1].message_id;
        assert_ne!(delivered.to_string(),question);
        let reply=rpc.call(METHOD_MSG_REPLY,serde_json::json!({"token":new_worker_tok,"message_id":delivered,"body":"yes"})).await;
        assert!(reply.get("error").is_none(),"{reply:?}");
        let ack=rpc.call(METHOD_INBOX_ACK,serde_json::json!({"token":new_worker_tok,"message_ids":[delivered]})).await;
        assert!(ack.get("error").is_none(),"{ack:?}");
        let waited=rpc.call(METHOD_EVENTS_WAIT,serde_json::json!({"token":new_lead_tok,"correlation_id":question,"timeout_ms":500})).await;
        assert_eq!(waited["result"]["items"][0]["body"],"yes","{waited:?}");

        // Ao chegar a Idle, briefing é injetado no worker.
        send_claude_hook(
            &mut rpc,
            &new_worker_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;
        send_claude_hook(
            &mut rpc,
            &new_lead_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;
        let log_after = wait_for_file(&worker_input_log).await;
        assert!(log_after.contains("Briefing de retomada"));

        // Novo worker commita e entrega; ciclo continua até APPROVED.
        fs::write(worker_spawned.worktree.join("src/ok.txt"), "completo\n").unwrap();
        git_in(&worker_spawned.worktree, &["add", "src/ok.txt"]).await;
        git_in(
            &worker_spawned.worktree,
            &["commit", "--quiet", "-m", "entrega retomada"],
        )
        .await;
        let head = git_in(&worker_spawned.worktree, &["rev-parse", "HEAD"]).await;
        let sig = rpc
            .call(
                METHOD_TASK_SIGNAL,
                serde_json::json!({
                    "token": new_worker_tok,
                    "signal": { "kind": "submitted", "commit": head },
                }),
            )
            .await;
        assert!(sig.get("error").is_none(), "signal: {sig:?}");

        let tid = TaskId::new("TASK-A2-1").unwrap();
        let mut final_status = TaskStatus::Submitted;
        for _ in 0..150 {
            let st = daemon.bus().get_task_state(&tid).await.unwrap().unwrap();
            final_status = st.status;
            if final_status == TaskStatus::Approved {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(final_status, TaskStatus::Approved);
        let after = rpc.call("run.delivery", delivery).await;
        let done = &after["result"]["nodes"][0];
        assert_eq!(done["ready"], true, "{done}");
        assert_eq!(done["commit"], head);
        assert_eq!(done["reserved"], false);
        assert_eq!(done["limits"], before["result"]["nodes"][0]["limits"]);
        assert_eq!(after["result"]["usage"]["uncached_tokens"], 127);
        assert_eq!(after["result"]["usage"]["credits_milli"], 214);
        // A tarefa anterior já foi aprovada, mas o HEAD do lead ainda não a contém.
        let dependent = rpc.call(METHOD_AGENT_TASK_CREATE, serde_json::json!({
            "token": new_lead_tok,
            "task": {
                "id":"TASK-A2-2","goal":"Usar o arquivo aprovado",
                "acceptance":["consome a implementação"],"allowed_paths":["docs/**"],
                "delivery":{"id":"orders","depends_on":["TASK-A2-1"]}
            }
        })).await;
        assert!(dependent.get("error").is_none(), "{dependent}");
        let blocked = rpc.call(METHOD_AGENT_SPAWN, serde_json::json!({
            "token":new_lead_tok,"profile":"worker_fake","task_id":"TASK-A2-2"
        })).await;
        assert!(blocked["error"]["message"].as_str().is_some_and(|m| m.contains("Integre o commit")), "{blocked}");
        assert!(!invasao.exists());
        let avisos = || SubjectFilter::parse("runs.run-lead-a2.policy_changed").unwrap();
        let eventos = daemon.bus().list(&avisos(), Some(1), 100).await.unwrap();
        assert_eq!(eventos.len(), 1);
        let _ = rpc.call(METHOD_TASK_SIGNAL, serde_json::json!({"token": new_worker_tok, "signal": {"kind":"submitted", "commit":head}})).await;
        assert_eq!(daemon.bus().list(&avisos(), Some(1), 100).await.unwrap().len(), 1);
        let cfg = fs::read_to_string(repo.join("octryx.toml")).unwrap();
        fs::write(repo.join("octryx.toml"), cfg.replace("deny_patterns = []", "deny_patterns = [\"diferente\"]")).unwrap();
        let _ = rpc.call(METHOD_TASK_SIGNAL, serde_json::json!({"token": new_worker_tok, "signal": {"kind":"submitted", "commit":head}})).await;
        assert_eq!(daemon.bus().list(&avisos(), Some(1), 100).await.unwrap().len(), 2);


        let divergente = rpc.call("policy.apply", serde_json::json!({"run_id":"run-lead-a2", "diferencas_esperadas":[]})).await;
        assert!(divergente.get("error").is_some(), "{divergente:?}");
        let consulta = rpc.call("policy.show", serde_json::json!({"run_id":"run-lead-a2"})).await;
        let aplicado = rpc.call("policy.apply", serde_json::json!({"run_id":"run-lead-a2", "diferencas_esperadas":consulta["result"]["diferencas"]})).await;
        assert_eq!(aplicado["result"]["aplicado"], true, "{aplicado:?}");
        let antiga = rpc.call(METHOD_HOOK_REPORT, serde_json::json!({"token":new_worker_tok,"harness":"claude-code","event":"PreToolUse","payload":{"tool_name":"Bash","tool_input":{"command":"git push origin main"}}})).await;
        assert_eq!(antiga["result"]["decision"]["action"], "deny", "{antiga:?}");
        fs::write(&worker_tok_file, "").unwrap();
        let novo = rpc.call(METHOD_AGENT_SPAWN, serde_json::json!({"token":new_lead_tok,"profile":"worker_fake"})).await;
        assert!(novo.get("error").is_none(), "{novo:?}");
        let novo_token = wait_for_file(&worker_tok_file).await;
        let nova = rpc.call(METHOD_HOOK_REPORT, serde_json::json!({"token":novo_token,"harness":"claude-code","event":"PreToolUse","payload":{"tool_name":"Bash","tool_input":{"command":"git push origin main"}}})).await;
        assert_eq!(nova["result"]["decision"]["action"], "allow", "{nova:?}");
        let depois = rpc.call("policy.show", serde_json::json!({"run_id":"run-lead-a2"})).await;
        assert_eq!(depois["result"]["diferencas"].as_array().unwrap().len(), 0);

        // Outro lead avança a mesma entrega sem tomar posse da tarefa aprovada.
        let token = delivery_lead(&mut rpc, repo, "orders-next", out_tmp.path()).await;
        let next = rpc.call(METHOD_AGENT_TASK_CREATE, serde_json::json!({
            "token":token, "task":{
                "id":"TASK-A2-3", "goal":"Usar a implementação", "acceptance":["ok"],
                "allowed_paths":["integration/**"], "base_ref":head,
                "delivery":{"id":"orders","depends_on":["TASK-A2-1"]}
            }
        })).await;
        assert!(next.get("error").is_none(), "{next}");
        let view = rpc.call("delivery.get", serde_json::json!({
            "run_id":"run-orders-next", "delivery_id":"orders"
        })).await;
        let nodes = view["result"]["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0]["commit"], head);
        assert_eq!(nodes[0]["run_id"], "run-lead-a2");
        assert_eq!(nodes[2]["run_id"], "run-orders-next");
        assert!(nodes[2]["wait"].is_null());
        let started = rpc.call(METHOD_AGENT_SPAWN, serde_json::json!({
            "token":token,"profile":"worker_fake","task_id":"TASK-A2-3"
        })).await;
        assert!(started.get("error").is_none(), "{started}");

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn resume_uses_resume_args_for_same_profile_and_briefing_for_different_profile() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        write_fake_agent_script(&lead_script, "LEAD");

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 3

[agents.native_lead]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_ARGV_OUT", "LEAD_INPUT_LOG", "LEAD_AUTO_HANDOFF"]

[agents.other_lead]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_ARGV_OUT", "LEAD_INPUT_LOG", "LEAD_AUTO_HANDOFF"]
"#,
            lead_script.display(),
            lead_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let script_for_factory = lead_script.clone();
        daemon.sessions().set_profile_adapter_override(
            "native_lead",
            Arc::new(move || {
                Box::new(NativeResumeTestAdapter {
                    script: script_for_factory.clone(),
                })
            }),
        );

        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let lead_tok_file = data_dir.path().join("lead.tok");
        let lead_argv_file = data_dir.path().join("lead.argv");
        let lead_input_log = data_dir.path().join("lead.log");
        let path_env = std::env::var("PATH").unwrap_or_default();

        let env_map = serde_json::json!({
            "PATH": path_env,
            "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
            "LEAD_ARGV_OUT": lead_argv_file.display().to_string(),
            "LEAD_INPUT_LOG": lead_input_log.display().to_string(),
            "LEAD_AUTO_HANDOFF": "1",
        });

        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "native_lead",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-nat",
                "env": env_map,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
        let lead_tok = wait_for_file(&lead_tok_file).await;

        // Hook captura `native_session_id` e coloca em Idle.
        rpc.call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": lead_tok,
                "harness": "claude-code",
                "event": "SessionStart",
                "payload": { "session_id": "nat-conv-999", "source": "startup" },
            }),
        )
        .await;

        // Pausa 1 -> captura `native_session_id = "nat-conv-999"`.
        let p1 = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-lead-nat", "reason": "user_pause" }),
            )
            .await;
        assert!(p1.get("error").is_none(), "p1: {p1:?}");

        // Uma falha de escrita não consome a pausa nem exige reiniciar o daemon.
        let occupied = repo.join(".octryx/resume-briefing.md");
        fs::create_dir_all(&occupied).unwrap();
        let refused = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id":"run-lead-nat","env":env_map,"cols":80,"rows":24,
                }),
            )
            .await;
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("briefing")),
            "{refused}"
        );
        fs::remove_dir(occupied).unwrap();

        // Retomada 1 com o MESMO perfil `native_lead` -> deve passar `resume_args` (`--resume-native nat-conv-999`).
        fs::write(&lead_tok_file, "").unwrap();
        fs::write(&lead_argv_file, "").unwrap();
        let r1 = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-nat",
                    "lead_args":["--test-flag","two words"],"env": env_map,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(r1.get("error").is_none(), "r1: {r1:?}");
        let tok_r1 = wait_for_file(&lead_tok_file).await;
        let argv_r1: Vec<String> =
            serde_json::from_str(&wait_for_file(&lead_argv_file).await).unwrap();
        assert!(
            argv_r1
                .windows(2)
                .any(|w| w == ["--test-flag", "two words"])
        );
        assert!(
            argv_r1
                .windows(2)
                .any(|w| w == ["--resume-native", "nat-conv-999"]),
            "mesmo perfil + id nativo deveria usar resume_args: {argv_r1:?}"
        );

        rpc.call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": tok_r1,
                "harness": "claude-code",
                "event": "SessionStart",
                "payload": { "source": "startup" },
            }),
        )
        .await;

        // Pausa 2.
        let p2 = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-lead-nat", "reason": "user_pause" }),
            )
            .await;
        assert!(p2.get("error").is_none(), "p2: {p2:?}");

        // Retomada 2 com OUTRO perfil `other_lead` -> NÃO usa `--resume-native`, e injeta briefing completo.
        fs::write(&lead_tok_file, "").unwrap();
        fs::write(&lead_argv_file, "").unwrap();
        fs::write(&lead_input_log, "").unwrap();
        let r2 = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-nat",
                    "lead_profile": "other_lead",
                    "env": env_map,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(r2.get("error").is_none(), "r2: {r2:?}");
        let tok_r2 = wait_for_file(&lead_tok_file).await;
        let argv_r2: Vec<String> =
            serde_json::from_str(&wait_for_file(&lead_argv_file).await).unwrap();
        assert!(
            !argv_r2.iter().any(|a| a == "--resume-native"),
            "outro perfil não pode usar resume_args: {argv_r2:?}"
        );

        send_claude_hook(
            &mut rpc,
            &tok_r2,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;
        let log_r2 = wait_for_file(&lead_input_log).await;
        assert!(log_r2.contains("sessão nova por briefing"));

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn resume_reports_divergence_without_overwriting_and_end_manages_checkpoints() {
    tokio::time::timeout(Duration::from_secs(20), async {
        // Parte A: divergência sem sobrescrita + run.end sem keep_checkpoints (remove refs).
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 3
keep_checkpoints = false

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_INPUT_LOG", "LEAD_AUTO_HANDOFF", "WORKER_TOK_OUT", "WORKER_INPUT_LOG", "WORKER_AUTO_HANDOFF"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_INPUT_LOG", "WORKER_AUTO_HANDOFF"]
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

        let env_map = serde_json::json!({
            "PATH": path_env,
            "LEAD_TOK_OUT": lead_tok_file.display().to_string(),
            "LEAD_AUTO_HANDOFF": "1",
            "WORKER_TOK_OUT": worker_tok_file.display().to_string(),
            "WORKER_INPUT_LOG": worker_input_log.display().to_string(),
            "WORKER_AUTO_HANDOFF": "1",
        });

        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-div",
                "env": env_map,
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
                    "id": "TASK-DIV-1",
                    "goal": "Testar divergência",
                    "acceptance": ["ok"],
                    "allowed_paths": ["**"],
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
                    "task_id": "TASK-DIV-1",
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

        let p_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-lead-div", "reason": "user_pause" }),
            )
            .await;
        assert!(p_resp.get("error").is_none());

        let stale=rpc.call(METHOD_RUN_END,serde_json::json!({"run_id":"run-lead-div","expected_paused_at":"2000-01-01T00:00:00Z"})).await;
        assert!(stale.get("error").is_some());
        // Durante a pausa, altera arquivos no worktree do worker externamente (K4).
        let edited_guide = concat!(include_str!("fixtures/project-guide.txt"), "EDITADO_EXTERNAMENTE_NA_PAUSA\n");
        fs::write(
            worker_spawned.worktree.join("README.md"),
            edited_guide,
        )
        .unwrap();
        fs::write(
            worker_spawned.worktree.join("manual.txt"),
            "ARQUIVO_MANUAL\n",
        )
        .unwrap();

        fs::write(&worker_tok_file, "").unwrap();
        fs::write(&worker_input_log, "").unwrap();
        let r_resp = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-div",
                    "env": env_map,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        let during_active=rpc.call(METHOD_RUN_END,serde_json::json!({"run_id":"run-lead-div","expected_paused_at":"2000-01-01T00:00:00Z"})).await;
        assert!(during_active.get("error").is_some());
        assert!(r_resp.get("error").is_none(), "resume: {r_resp:?}");
        let resumed: RunResumeResult = serde_json::from_value(r_resp["result"].clone()).unwrap();
        assert!(
            !resumed.divergences.is_empty(),
            "divergência deveria aparecer no resultado"
        );
        assert!(
            resumed
                .divergences
                .iter()
                .any(|d| d.contains("README.md") && d.contains("manual.txt")),
            "divergences: {:?}",
            resumed.divergences
        );

        // Nada foi sobrescrito no worktree.
        assert_eq!(
            fs::read_to_string(worker_spawned.worktree.join("README.md")).unwrap(),
            edited_guide
        );
        assert_eq!(
            fs::read_to_string(worker_spawned.worktree.join("manual.txt")).unwrap(),
            "ARQUIVO_MANUAL\n"
        );

        // Briefing recebido pelo worker menciona a divergência.
        let new_worker_tok = wait_for_file(&worker_tok_file).await;
        send_claude_hook(
            &mut rpc,
            &new_worker_tok,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;
        let w_log = wait_for_file_contains(&worker_input_log, "Divergência detectada").await;
        assert!(w_log.contains("manual.txt"));

        // Cria um segundo checkpoint pausando de novo e depois chama `run.end` com `keep_checkpoints = false`.
        rpc.call(
            METHOD_RUN_PAUSE,
            serde_json::json!({ "run_id": "run-lead-div", "reason": "user_pause" }),
        )
        .await;
        let refs_before = git_in(
            repo,
            &["for-each-ref", "refs/octryx/checkpoints/run-lead-div/"],
        )
        .await;
        assert!(!refs_before.is_empty());

        let current=rpc.call(METHOD_RUN_GET,serde_json::json!({"run_id":"run-lead-div"})).await;
        let stamp=current["result"]["manifest"]["paused_at"].as_str().unwrap();
        let end_resp = rpc
            .call(METHOD_RUN_END, serde_json::json!({ "run_id": "run-lead-div","expected_paused_at": stamp }))
            .await;
        assert!(end_resp.get("error").is_none(), "run.end: {end_resp:?}");
        assert_eq!(end_resp["result"]["status"], "ENDED");
        assert_eq!(end_resp["result"]["keep_checkpoints"], false);
        assert!(end_resp["result"]["summary"]["tasks"].is_array());
        assert!(end_resp["result"]["summary"]["sessions"].is_array());

        let get_ended: octryx_core::api::RunInfo = serde_json::from_value(
            rpc.call(METHOD_RUN_GET, serde_json::json!({ "run_id": "run-lead-div" }))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(get_ended.status, RunStatus::Ended);

        let refs_after = git_in(
            repo,
            &["for-each-ref", "refs/octryx/checkpoints/run-lead-div/"],
        )
        .await;
        assert!(
            refs_after.is_empty(),
            "refs deveriam ser removidos com keep_checkpoints=false: {refs_after}"
        );

        daemon.shutdown().await.unwrap();

        // Parte B: `run.end` com `keep_checkpoints = true` preserva refs.
        let data_dir_b = TempDir::new().unwrap();
        let repo_b_tmp = TempDir::new().unwrap();
        let repo_b = repo_b_tmp.path();
        let lead_b = repo_b.join("lead_fake.py");
        write_fake_agent_script(&lead_b, "LEAD");
        let toml_b = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 2
keep_checkpoints = true

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "LEAD_AUTO_HANDOFF"]
"#,
            lead_b.display()
        );
        init_git_repo_with_commit(repo_b, &toml_b).await;

        let daemon_b = start_daemon(DaemonConfig {
            data_dir: data_dir_b.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc_b = RpcClient::connect(daemon_b.socket_path()).await;
        let tok_b_file = data_dir_b.path().join("lead_b.tok");

        rpc_b
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead_fake",
                    "role": "lead",
                    "workdir": repo_b,
                    "session_id": "lead-keep",
                    "env": {
                        "PATH": std::env::var("PATH").unwrap_or_default(),
                        "LEAD_TOK_OUT": tok_b_file.display().to_string(),
                        "LEAD_AUTO_HANDOFF": "1",
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        let tok_b = wait_for_file(&tok_b_file).await;
        send_claude_hook(
            &mut rpc_b,
            &tok_b,
            "SessionStart",
            serde_json::json!({ "source": "startup" }),
        )
        .await;

        rpc_b
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-lead-keep", "reason": "user_pause" }),
            )
            .await;
        let end_b = rpc_b
            .call(METHOD_RUN_END, serde_json::json!({ "run_id": "run-lead-keep" }))
            .await;
        assert!(end_b.get("error").is_none(), "end_b: {end_b:?}");
        assert_eq!(end_b["result"]["keep_checkpoints"], true);

        let refs_kept = git_in(
            repo_b,
            &["for-each-ref", "refs/octryx/checkpoints/run-lead-keep/"],
        )
        .await;
        assert!(
            !refs_kept.is_empty(),
            "refs deveriam ser preservados com keep_checkpoints=true"
        );

        let ended_evs = daemon_b
            .bus()
            .list(
                &SubjectFilter::parse("runs.run-lead-keep.ended").unwrap(),
                Some(1),
                5,
            )
            .await
            .unwrap();
        assert_eq!(ended_evs.len(), 1);

        daemon_b.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

struct MutableClock {
    now: Mutex<DateTime<Utc>>,
}

impl MutableClock {
    fn new(start: DateTime<Utc>) -> Self {
        Self {
            now: Mutex::new(start),
        }
    }
    fn advance(&self, delta: ChronoDuration) {
        let mut g = self.now.lock().unwrap();
        *g += delta;
    }
}

impl Clock for MutableClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

#[tokio::test]
async fn pause_stops_guardrail_clocks_k6() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let lead_script = repo.join("lead_fake.py");
        let worker_script = repo.join("worker_fake.py");
        write_fake_agent_script(&lead_script, "LEAD");
        write_fake_agent_script(&worker_script, "WORKER");

        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[pause]
grace_seconds = 1

[guardrails]
max_minutes = 10
max_total_minutes = 15

[agents.lead_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "LEAD_TOK_OUT", "WORKER_TOK_OUT"]

[agents.worker_fake]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT"]
"#,
            lead_script.display(),
            worker_script.display()
        );
        init_git_repo_with_commit(repo, &toml).await;

        let clock = Arc::new(MutableClock::new(Utc::now()));
        let bus: Arc<dyn EventBus> = Arc::new(
            SqliteBus::open_with_clock(data_dir.path().join("octryx.db"), clock.clone()).unwrap(),
        );
        let service =
            SessionService::new(bus.clone(), clock.clone(), data_dir.path().to_path_buf());

        let lead_tok_file = data_dir.path().join("lead.tok");
        let worker_tok_file = out_tmp.path().join("worker.tok");
        let mut env = BTreeMap::new();
        env.insert(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        );
        env.insert(
            "LEAD_TOK_OUT".to_string(),
            lead_tok_file.display().to_string(),
        );
        env.insert(
            "WORKER_TOK_OUT".to_string(),
            worker_tok_file.display().to_string(),
        );

        service
            .spawn(SessionSpawnParams {
                profile: "lead_fake".to_string(),
                role: SessionRole::Lead,
                workdir: repo.to_path_buf(),
                session_id: Some(SessionId::new("lead-k6").unwrap()),
                task_id: None,
                extra_args: vec![],
                env: env.clone(),
                cols: 80,
                rows: 24,
                managed_worktree: false,
                no_sandbox: false,
            })
            .await
            .unwrap();
        let lead_tok = wait_for_file(&lead_tok_file).await;

        let task: octryx_core::Task = serde_json::from_value(serde_json::json!({
            "id": "TASK-K6-1",
            "goal": "Testar pausa do relógio",
            "acceptance": ["ok"],
            "allowed_paths": ["**"],
            "limits": { "max_rounds": 3, "max_minutes": 10, "max_total_minutes": 15 }
        }))
        .unwrap();
        service
            .agent_task_create(octryx_core::api::AgentTaskCreateParams {
                token: lead_tok.clone(),
                task,
            })
            .await
            .unwrap();

        let spawned = service
            .agent_spawn(octryx_core::api::AgentSpawnParams {
                function: None,
                token: lead_tok,
                profile: Some("worker_fake".to_string()),
                task_id: Some(TaskId::new("TASK-K6-1").unwrap()),
                prompt: None,
            })
            .await
            .unwrap();
        let _ = wait_for_file(&worker_tok_file).await;

        // 4 minutos ativos antes da pausa.
        clock.advance(ChronoDuration::minutes(4));
        let paused = service
            .pause_run(octryx_core::api::RunPauseParams {
                run_id: Some(octryx_core::RunId::new("run-lead-k6").unwrap()),
                token: None,
                reason: octryx_core::api::PauseReason::UserPause,
            })
            .await
            .unwrap();
        assert_eq!(
            paused.manifest.unwrap().elapsed_minutes.get("TASK-K6-1"),
            Some(&(4, 4))
        );

        // Passa 2 horas (120 min) enquanto a run está PAUSADA!
        clock.advance(ChronoDuration::minutes(120));

        fs::write(&worker_tok_file, "").unwrap();
        let mut request = RunResumeParams {
            expected_paused_at: Some(clock.now()),
            lead_args: Vec::new(),
            run_id: octryx_core::RunId::new("run-lead-k6").unwrap(),
            lead_profile: None,
            env,
            cols: 80,
            rows: 24,
            no_sandbox: None,
        };
        assert!(service.resume_run(request.clone()).await.is_err());
        request.expected_paused_at = None;
        service.resume_run(request).await.unwrap();
        let new_worker_tok = wait_for_file(&worker_tok_file).await;

        // Mais 2 minutos ativos depois da retomada (total ativo = 6 min < 10 e < 15!).
        clock.advance(ChronoDuration::minutes(2));
        let sig_res = service
            .task_signal(octryx_core::api::TaskSignalParams {
                token: new_worker_tok,
                signal: octryx_core::api::TaskSignal::Progress {
                    note: "ainda dentro do orçamento".to_string(),
                },
            })
            .await;
        assert!(
            sig_res.is_ok(),
            "relógio pausado não deve disparar timeout após retomada: {sig_res:?}"
        );
        let _ = spawned;
        service.shutdown_all().await;
    })
    .await
    .unwrap();
}

async fn delivery_lead(rpc: &mut RpcClient, repo: &Path, session: &str, out: &Path) -> String {
    let file = out.join(format!("{session}.tok"));
    let result = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile":"lead_fake","role":"lead","workdir":repo,"session_id":session,
                "env":{"PATH":std::env::var("PATH").unwrap(),"LEAD_TOK_OUT":file},
                "cols":80,"rows":24
            }),
        )
        .await;
    assert!(result.get("error").is_none(), "{result}");
    wait_for_file(&file).await
}

#[tokio::test]
async fn delivery_is_scoped_to_project_and_holds_reservations_across_runs_and_restart() {
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = format!(
        r#"
[notify]
command = []
[policy]
lead_sandbox = "none"
worker_sandbox = "none"
[agents.lead_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT"]
"#,
        fake.display()
    );
    for repo in [&project, &other] {
        init_git_repo_with_commit(repo.path(), &toml).await;
    }
    let config = || DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    };
    let daemon = start_daemon(config()).await.unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let a = delivery_lead(&mut rpc, project.path(), "first", out.path()).await;
    let b = delivery_lead(&mut rpc, project.path(), "second", out.path()).await;
    delivery_lead(&mut rpc, other.path(), "outside", out.path()).await;
    let scope = |run: &str| json!({"run_id":run,"delivery_id":"orders"});
    let view = rpc.call("delivery.get", scope("run-second")).await;
    assert_eq!(view["result"]["nodes"], json!([]), "{view}");
    let invalid = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-second","delivery_id":"../bad"}),
        )
        .await;
    assert!(invalid.get("error").is_some(), "{invalid}");
    let task = |id: &str, run: &str, delivery: &str, deps: &[&str]| {
        json!({"task":{
            "run_id":run,"id":id,"goal":"Atualizar pedidos","acceptance":["OK"],
            "allowed_paths":[format!("src/{id}/**")],
            "delivery":{"id":delivery,"resources":["db:orders"],"depends_on":deps}
        }})
    };
    let first = rpc
        .call("task.create", task("A", "run-first", "orders", &[]))
        .await;
    assert!(first.get("error").is_none(), "{first}");
    let active = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":a,"profile":"lead_fake","task_id":"A"}),
        )
        .await;
    assert!(active.get("error").is_none(), "{active}");
    for (run, delivery) in [
        ("run-outside", "orders"),
        ("run-second", "another"),
        ("run-first", "another"),
    ] {
        let denied = rpc
            .call("task.create", task("B", run, delivery, &["A"]))
            .await;
        assert_eq!(denied["error"]["code"], -32002, "{denied}");
    }
    let duplicate = rpc
        .call("task.create", task("A", "run-second", "orders", &[]))
        .await;
    assert!(duplicate.get("error").is_some(), "{duplicate}");
    let second = rpc
        .call("task.create", task("B", "run-second", "orders", &["A"]))
        .await;
    assert!(second.get("error").is_none(), "{second}");
    let unrelated = rpc
        .call("task.create", task("C", "run-second", "other", &[]))
        .await;
    assert!(unrelated.get("error").is_none(), "{unrelated}");
    let blocked = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":b,"profile":"lead_fake","task_id":"C"}),
        )
        .await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("Reserva de A")),
        "{blocked}"
    );
    let outside = rpc.call("delivery.get", scope("run-outside")).await;
    assert_eq!(outside["result"]["nodes"], json!([]), "{outside}");
    let end = rpc
        .call(METHOD_RUN_END, json!({"run_id":"run-first"}))
        .await;
    assert!(end.get("error").is_none(), "{end}");
    drop(rpc);
    daemon.shutdown().await.unwrap();

    let daemon = start_daemon(config()).await.unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let view = rpc.call("delivery.get", scope("run-second")).await;
    let nodes = view["result"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "{view}");
    assert_eq!(nodes[0]["id"], "A");
    assert_eq!(nodes[0]["delivery_id"], "orders");
    assert_eq!(nodes[0]["run_status"], "ENDED");
    assert_eq!(nodes[0]["reserved"], true, "{view}");
    assert_eq!(nodes[1]["id"], "B");
    assert!(
        nodes[1]["wait"]
            .as_str()
            .is_some_and(|s| s.contains("revisão")),
        "{view}"
    );
    let other = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-second","delivery_id":"other"}),
        )
        .await;
    assert!(
        other["result"]["nodes"][0]["wait"]
            .as_str()
            .is_some_and(|s| s.contains("Reserva de A")),
        "{other}"
    );
    let cancelled = rpc.call("task.cancel", json!({"task_id":"A"})).await;
    assert!(cancelled.get("error").is_none(), "{cancelled}");
    let view = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-second","delivery_id":"other"}),
        )
        .await;
    assert!(view["result"]["nodes"][0]["wait"].is_null(), "{view}");
    daemon.shutdown().await.unwrap();
}

async fn init_project_repo(dir: &Path, toml_contents: &str, project_id: Option<&str>) {
    init_git_repo_with_commit(dir, toml_contents).await;
    if let Some(id) = project_id {
        let proj_dir = dir.join("octryx");
        fs::create_dir_all(&proj_dir).unwrap();
        fs::write(proj_dir.join("projeto.toml"), format!("id = \"{id}\"\n")).unwrap();
        git_in(dir, &["add", "octryx/projeto.toml"]).await;
        git_in(dir, &["commit", "--quiet", "-m", "add project manifest"]).await;
    }
}

fn delivery_test_config_toml(fake: &Path) -> String {
    format!(
        r#"
[notify]
command = []
[policy]
lead_sandbox = "none"
worker_sandbox = "none"
[agents.lead_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT"]
"#,
        fake.display()
    )
}

#[tokio::test]
async fn project_id_confirmed_clones_share_delivery_via_human_task_create() {
    use octryx_core::project::bind_project_confirmed;
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let clone_a = TempDir::new().unwrap();
    let clone_b = TempDir::new().unwrap();
    let other = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = delivery_test_config_toml(&fake);

    init_project_repo(clone_a.path(), &toml, Some("proj-shared")).await;
    init_project_repo(clone_b.path(), &toml, Some("proj-shared")).await;
    init_project_repo(other.path(), &toml, Some("proj-other")).await;

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let a = delivery_lead(&mut rpc, clone_a.path(), "first", out.path()).await;
    let b = delivery_lead(&mut rpc, clone_b.path(), "second", out.path()).await;
    delivery_lead(&mut rpc, other.path(), "outside", out.path()).await;

    let task = |id: &str, run: &str, delivery: &str, deps: &[&str]| {
        json!({"task":{
            "run_id":run,"id":id,"goal":"Compartilhar entrega","acceptance":["OK"],
            "allowed_paths":[format!("src/{id}/**")],
            "delivery":{"id":delivery,"resources":["db:orders"],"depends_on":deps}
        }})
    };
    let first = rpc
        .call("task.create", task("A", "run-first", "orders", &[]))
        .await;
    assert!(first.get("error").is_none(), "{first}");
    bind_project_confirmed(clone_b.path(), data.path()).unwrap();

    let active = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":a,"profile":"lead_fake","task_id":"A"}),
        )
        .await;
    assert!(active.get("error").is_none(), "{active}");

    let view = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-second","delivery_id":"orders"}),
        )
        .await;
    let nodes = view["result"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1, "{view}");
    assert_eq!(nodes[0]["id"], "A");

    let denied_outside = rpc
        .call("task.create", task("X", "run-outside", "orders", &["A"]))
        .await;
    assert_eq!(denied_outside["error"]["code"], -32002, "{denied_outside}");
    let denied_wrong_delivery = rpc
        .call("task.create", task("Y", "run-second", "another", &["A"]))
        .await;
    assert_eq!(
        denied_wrong_delivery["error"]["code"], -32002,
        "{denied_wrong_delivery}"
    );

    let second = rpc
        .call("task.create", task("B", "run-second", "orders", &["A"]))
        .await;
    assert!(second.get("error").is_none(), "{second}");

    let conflict = rpc
        .call("task.create", task("C", "run-second", "other", &[]))
        .await;
    assert!(conflict.get("error").is_none(), "{conflict}");
    let blocked = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":b,"profile":"lead_fake","task_id":"C"}),
        )
        .await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("Reserva de A")),
        "{blocked}"
    );

    let outside_view = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-outside","delivery_id":"orders"}),
        )
        .await;
    assert_eq!(outside_view["result"]["nodes"], json!([]), "{outside_view}");

    let end = rpc
        .call(METHOD_RUN_END, json!({"run_id":"run-first"}))
        .await;
    assert!(end.get("error").is_none(), "{end}");
    let after_end = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-second","delivery_id":"orders"}),
        )
        .await;
    let nodes = after_end["result"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "{after_end}");
    assert_eq!(nodes[0]["id"], "A");
    assert_eq!(nodes[0]["run_status"], "ENDED");
    assert_eq!(nodes[0]["reserved"], true);
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_id_confirmed_clones_share_delivery_via_lead_task_create() {
    use octryx_core::project::bind_project_confirmed;
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let clone_a = TempDir::new().unwrap();
    let clone_b = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = delivery_test_config_toml(&fake);

    init_project_repo(clone_a.path(), &toml, Some("proj-lead")).await;
    init_project_repo(clone_b.path(), &toml, Some("proj-lead")).await;

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let a = delivery_lead(&mut rpc, clone_a.path(), "lead-a", out.path()).await;
    let b = delivery_lead(&mut rpc, clone_b.path(), "lead-b", out.path()).await;

    let agent_task = |token: &str, id: &str, delivery: &str, deps: &[&str]| {
        json!({
            "token": token,
            "task": {
                "id": id,
                "goal": "Entrega via lead",
                "acceptance": ["OK"],
                "allowed_paths": [format!("src/{id}/**")],
                "delivery": {"id": delivery, "resources": ["db:orders"], "depends_on": deps}
            }
        })
    };

    let created_a = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            agent_task(&a, "LA", "orders", &[]),
        )
        .await;
    assert!(created_a.get("error").is_none(), "{created_a}");
    bind_project_confirmed(clone_b.path(), data.path()).unwrap();

    let active = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":a,"profile":"lead_fake","task_id":"LA"}),
        )
        .await;
    assert!(active.get("error").is_none(), "{active}");

    let created_b = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            agent_task(&b, "LB", "orders", &["LA"]),
        )
        .await;
    assert!(created_b.get("error").is_none(), "{created_b}");

    let created_c = rpc
        .call(METHOD_AGENT_TASK_CREATE, agent_task(&b, "LC", "other", &[]))
        .await;
    assert!(created_c.get("error").is_none(), "{created_c}");
    let blocked = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":b,"profile":"lead_fake","task_id":"LC"}),
        )
        .await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .is_some_and(|s| s.contains("Reserva de LA")),
        "{blocked}"
    );

    let view = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-lead-b","delivery_id":"orders"}),
        )
        .await;
    let nodes = view["result"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "{view}");
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_id_late_binding_visible_without_reopening_run() {
    use octryx_core::project::bind_project_confirmed;
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let clone_a = TempDir::new().unwrap();
    let clone_b = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = delivery_test_config_toml(&fake);

    init_project_repo(clone_a.path(), &toml, Some("proj-late")).await;
    init_project_repo(clone_b.path(), &toml, Some("proj-late")).await;

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    delivery_lead(&mut rpc, clone_a.path(), "late-a", out.path()).await;
    let b = delivery_lead(&mut rpc, clone_b.path(), "late-b", out.path()).await;

    let first = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-late-a","id":"T-LATE-A","goal":"Primeira","acceptance":["OK"],
                "allowed_paths":["src/a/**"],
                "delivery":{"id":"orders","resources":["db:late"],"depends_on":[]}
            }}),
        )
        .await;
    assert!(first.get("error").is_none(), "{first}");

    // Antes do vínculo humano da segunda pasta: isolada.
    let before = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-late-b","delivery_id":"orders"}),
        )
        .await;
    assert_eq!(before["result"]["nodes"], json!([]), "{before}");
    let denied = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            json!({
                "token": b,
                "task": {
                    "id": "T-LATE-B", "goal": "Segunda", "acceptance": ["OK"],
                    "allowed_paths": ["src/b/**"],
                    "delivery": {"id": "orders", "resources": [], "depends_on": ["T-LATE-A"]}
                }
            }),
        )
        .await;
    assert_eq!(denied["error"]["code"], -32002, "{denied}");

    // Confirma o vínculo sem reabrir run-late-b.
    bind_project_confirmed(clone_b.path(), data.path()).unwrap();

    let after = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-late-b","delivery_id":"orders"}),
        )
        .await;
    let nodes = after["result"]["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1, "{after}");
    assert_eq!(nodes[0]["id"], "T-LATE-A");

    let allowed = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            json!({
                "token": b,
                "task": {
                    "id": "T-LATE-B", "goal": "Segunda", "acceptance": ["OK"],
                    "allowed_paths": ["src/b/**"],
                    "delivery": {"id": "orders", "resources": [], "depends_on": ["T-LATE-A"]}
                }
            }),
        )
        .await;
    assert!(allowed.get("error").is_none(), "{allowed}");
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_id_unconfirmed_clone_remains_isolated() {
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let clone_a = TempDir::new().unwrap();
    let clone_b = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = delivery_test_config_toml(&fake);

    init_project_repo(clone_a.path(), &toml, Some("proj-unconf")).await;
    init_project_repo(clone_b.path(), &toml, Some("proj-unconf")).await;

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let a = delivery_lead(&mut rpc, clone_a.path(), "unc-a", out.path()).await;
    let b = delivery_lead(&mut rpc, clone_b.path(), "unc-b", out.path()).await;

    let first = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-unc-a","id":"T-UNC-A","goal":"Primeira","acceptance":["OK"],
                "allowed_paths":["src/a/**"],
                "delivery":{"id":"orders","resources":["db:unc"],"depends_on":[]}
            }}),
        )
        .await;
    assert!(first.get("error").is_none(), "{first}");
    let active = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":a,"profile":"lead_fake","task_id":"T-UNC-A"}),
        )
        .await;
    assert!(active.get("error").is_none(), "{active}");

    let view = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-unc-b","delivery_id":"orders"}),
        )
        .await;
    assert_eq!(view["result"]["nodes"], json!([]), "{view}");

    let denied = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-unc-b","id":"T-UNC-B","goal":"Depende","acceptance":["OK"],
                "allowed_paths":["src/b/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":["T-UNC-A"]}
            }}),
        )
        .await;
    assert_eq!(denied["error"]["code"], -32002, "{denied}");

    // Sem confirmação, clone_b não enxerga a reserva de T-UNC-A.
    let unrelated = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-unc-b","id":"T-UNC-C","goal":"Independente","acceptance":["OK"],
                "allowed_paths":["src/c/**"],
                "delivery":{"id":"other","resources":["db:unc"],"depends_on":[]}
            }}),
        )
        .await;
    assert!(unrelated.get("error").is_none(), "{unrelated}");
    let spawn_b = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":b,"profile":"lead_fake","task_id":"T-UNC-C"}),
        )
        .await;
    assert!(spawn_b.get("error").is_none(), "{spawn_b}");
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_id_worker_worktree_manifest_cannot_override_run_project() {
    use octryx_core::project::{ProjectError, bind_project_confirmed};
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let clone_a = TempDir::new().unwrap();
    let clone_b = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = delivery_test_config_toml(&fake);

    init_project_repo(clone_a.path(), &toml, Some("proj-alpha")).await;
    init_project_repo(clone_b.path(), &toml, Some("proj-beta")).await;

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let a = delivery_lead(&mut rpc, clone_a.path(), "wt-a", out.path()).await;
    delivery_lead(&mut rpc, clone_b.path(), "wt-b", out.path()).await;

    let first = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-wt-a","id":"T-WT-A","goal":"Origem alpha","acceptance":["OK"],
                "allowed_paths":["src/a/**"],
                "delivery":{"id":"orders","resources":["db:wt"],"depends_on":[]}
            }}),
        )
        .await;
    assert!(first.get("error").is_none(), "{first}");
    let spawned = rpc
        .call(
            METHOD_AGENT_SPAWN,
            json!({"token":a,"profile":"lead_fake","task_id":"T-WT-A"}),
        )
        .await;
    assert!(spawned.get("error").is_none(), "{spawned}");
    let wt_path = PathBuf::from(spawned["result"]["worktree"].as_str().unwrap());

    // Altera o manifesto dentro do worktree do worker para o ID do outro projeto.
    let wt_manifest = wt_path.join("octryx/projeto.toml");
    fs::write(&wt_manifest, "id = \"proj-beta\"\n").unwrap();
    assert!(matches!(
        bind_project_confirmed(&wt_path, data.path()),
        Err(ProjectError::ManagedWorktree { .. })
    ));

    // O acesso continua seguindo a pasta da execução (clone_a), nunca o worktree.
    let view_b = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-wt-b","delivery_id":"orders"}),
        )
        .await;
    assert_eq!(view_b["result"]["nodes"], json!([]), "{view_b}");

    let denied_b = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-wt-b","id":"T-WT-B","goal":"Tentar cruzar","acceptance":["OK"],
                "allowed_paths":["src/b/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":["T-WT-A"]}
            }}),
        )
        .await;
    assert_eq!(denied_b["error"]["code"], -32002, "{denied_b}");

    let allowed_a = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-wt-a","id":"T-WT-A2","goal":"Mesmo projeto","acceptance":["OK"],
                "allowed_paths":["src/a2/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":["T-WT-A"]}
            }}),
        )
        .await;
    assert!(allowed_a.get("error").is_none(), "{allowed_a}");
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn project_id_fallbacks_without_manifest_and_on_lock_timeout() {
    use octryx_core::project::{bind_project_confirmed, registry_lock_path};
    use serde_json::json;

    let data = TempDir::new().unwrap();
    let plain_a = TempDir::new().unwrap();
    let plain_b = TempDir::new().unwrap();
    let lock_a = TempDir::new().unwrap();
    let lock_b = TempDir::new().unwrap();
    let out = TempDir::new().unwrap();
    let fake = out.path().join("lead.py");
    write_fake_agent_script(&fake, "LEAD");
    let toml = delivery_test_config_toml(&fake);

    init_project_repo(plain_a.path(), &toml, None).await;
    init_project_repo(plain_b.path(), &toml, None).await;
    init_project_repo(lock_a.path(), &toml, Some("proj-timeout")).await;
    init_project_repo(lock_b.path(), &toml, Some("proj-timeout")).await;

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().into(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let sock = daemon.socket_path().to_path_buf();
    let mut rpc = RpcClient::connect(&sock).await;

    // Parte A: sem octryx/projeto.toml, vale comparação exclusiva por pasta.
    delivery_lead(&mut rpc, plain_a.path(), "plain-1", out.path()).await;
    delivery_lead(&mut rpc, plain_a.path(), "plain-2", out.path()).await;
    delivery_lead(&mut rpc, plain_b.path(), "plain-3", out.path()).await;

    let p1 = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-plain-1","id":"T-PLAIN-1","goal":"Base","acceptance":["OK"],
                "allowed_paths":["src/p1/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":[]}
            }}),
        )
        .await;
    assert!(p1.get("error").is_none(), "{p1}");
    let p2 = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-plain-2","id":"T-PLAIN-2","goal":"Mesma pasta","acceptance":["OK"],
                "allowed_paths":["src/p2/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":["T-PLAIN-1"]}
            }}),
        )
        .await;
    assert!(p2.get("error").is_none(), "{p2}");
    let p3_denied = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-plain-3","id":"T-PLAIN-3","goal":"Outra pasta","acceptance":["OK"],
                "allowed_paths":["src/p3/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":["T-PLAIN-1"]}
            }}),
        )
        .await;
    assert_eq!(p3_denied["error"]["code"], -32002, "{p3_denied}");

    // Parte B: clones confirmados, porém projects.lock ocupado (timeout da trava).
    delivery_lead(&mut rpc, lock_a.path(), "lock-1", out.path()).await;
    delivery_lead(&mut rpc, lock_a.path(), "lock-2", out.path()).await;
    delivery_lead(&mut rpc, lock_b.path(), "lock-3", out.path()).await;

    let l1 = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-lock-1","id":"T-LOCK-1","goal":"Base lock","acceptance":["OK"],
                "allowed_paths":["src/l1/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":[]}
            }}),
        )
        .await;
    assert!(l1.get("error").is_none(), "{l1}");
    bind_project_confirmed(lock_b.path(), data.path()).unwrap();

    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(registry_lock_path(data.path()))
        .unwrap();
    lock_file.try_lock().unwrap();

    // Durante espera de até 2s na trava, o executor Tokio deve seguir respondendo rápido.
    let mut ping_rpc = RpcClient::connect(&sock).await;
    let create_req = rpc.call(
        "task.create",
        json!({"task":{
            "run_id":"run-lock-2","id":"T-LOCK-SAME","goal":"Mesma pasta sob timeout",
            "acceptance":["OK"],"allowed_paths":["src/l2/**"],
            "delivery":{"id":"orders","resources":[],"depends_on":["T-LOCK-1"]}
        }}),
    );
    let ping_req = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let started = std::time::Instant::now();
        let resp = ping_rpc.call("system.ping", json!({})).await;
        assert!(resp.get("error").is_none(), "{resp}");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "executor Tokio ficou bloqueado durante espera da trava: {:?}",
            started.elapsed()
        );
    };
    let (l_same, ()) = tokio::join!(create_req, ping_req);
    assert!(
        l_same.get("error").is_none(),
        "criação na mesma pasta não pode falhar em timeout da trava: {l_same}"
    );

    // Em outra pasta, com timeout da trava, cai para comparação por pasta (não compartilha).
    let l_cross = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-lock-3","id":"T-LOCK-CROSS","goal":"Outra pasta sob timeout",
                "acceptance":["OK"],"allowed_paths":["src/l3/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":["T-LOCK-1"]}
            }}),
        )
        .await;
    assert_eq!(l_cross["error"]["code"], -32002, "{l_cross}");

    // Tarefa sem dependência entre pastas continua sendo criada normalmente mesmo com trava presa.
    let l_local = rpc
        .call(
            "task.create",
            json!({"task":{
                "run_id":"run-lock-3","id":"T-LOCK-LOCAL","goal":"Local sob timeout",
                "acceptance":["OK"],"allowed_paths":["src/l3-local/**"],
                "delivery":{"id":"orders","resources":[],"depends_on":[]}
            }}),
        )
        .await;
    assert!(
        l_local.get("error").is_none(),
        "criação de tarefa não pode falhar em timeout da trava: {l_local}"
    );

    drop(lock_file);

    // Liberada a trava, os clones confirmados voltam a compartilhar normalmente.
    let view = rpc
        .call(
            "delivery.get",
            json!({"run_id":"run-lock-3","delivery_id":"orders"}),
        )
        .await;
    let nodes = view["result"]["nodes"].as_array().unwrap();
    assert!(
        nodes.iter().any(|n| n["id"] == "T-LOCK-1"),
        "esperava ver T-LOCK-1 após liberar trava: {view}"
    );
    daemon.shutdown().await.unwrap();
}

//! Ponta a ponta da Fase 4b (TASK-C1):
//! - Determinísticos (X1, X3, X4):
//!   1. Pausa no meio da rodada (`octryx pause` / `pause_run`), preservação de worktree + inbox,
//!      retomada com lead em outro perfil (`run.resume`), ciclo até `APPROVED` e `octryx end` com
//!      `keep_checkpoints = false` (refs removidas) e `keep_checkpoints = true` (refs mantidas).
//!   2. `kill -9` no `octryxd` real durante a run → remoção do `manifest.json` → reinício →
//!      `octryx runs` mostra `PAUSED` (`reason: daemon_crash`, `clean: false`) → `run.resume` →
//!      inbox e worktree preservados → `APPROVED` → `octryx end` sem processos órfãos.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::kill as signal_process;
use nix::unistd::Pid;
use octryx_core::api::{
    AgentSpawnResult, METHOD_RUN_RESUME, PauseReason, RunInfo, RunResumeResult, RunStatus,
};
use octryx_core::{AgentProfile, OctryxConfig};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::UnixStream;

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().expect("child").id()
    }

    fn kill_sigkill(&mut self) -> u32 {
        let pid = self.pid();
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
        if let Some(mut child) = self.child.take() {
            let _ = child.wait();
        }
        pid
    }

    fn terminate_gracefully(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let pid = self.pid();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        let child = self.child.as_mut().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                self.child.take();
                return status;
            }
            assert!(Instant::now() < deadline, "pid {pid} não encerrou");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

/// Compila o daemon uma vez por processo. No macOS, cada `cargo build` copia o binário de novo,
/// e um teste paralelo podia iniciá-lo no meio da troca.
fn octryxd_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let sibling = octryx_bin().with_file_name("octryxd");
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace");
        let out = Command::new(env!("CARGO"))
            .current_dir(&workspace)
            .args(["build", "-p", "octryxd", "--bin", "octryxd"])
            .output()
            .expect("cargo build octryxd");
        assert!(
            out.status.success(),
            "cargo build -p octryxd falhou: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        sibling
    })
    .clone()
}

fn run_octryx(data_dir: &Path, cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("octryx")
}

fn spawn_daemon(data_dir: &Path) -> ChildGuard {
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join("octryxd.log"))
        .unwrap();
    let child = Command::new(octryxd_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("octryxd");
    let guard = ChildGuard::new(child);
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if run_octryx(data_dir, data_dir, &["status"]).status.success() {
            return guard;
        }
        assert!(
            Instant::now() < deadline,
            "octryxd não ficou pronto em {}; log:\n{}",
            data_dir.display(),
            fs::read_to_string(data_dir.join("octryxd.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn is_pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn wait_for_pid_dead(pid: u32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !is_pid_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("processo PID {pid} continuou vivo após término/queda");
}

fn process_group_exists(pgid: u32) -> bool {
    let pgid = i32::try_from(pgid).expect("process group id fits i32");
    !matches!(
        signal_process(Pid::from_raw(-pgid), None),
        Err(Errno::ESRCH)
    )
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    run_git_with_env(dir, args, &[])
}

fn run_git_with_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "Octryx")
        .env("GIT_AUTHOR_EMAIL", "octryx@localhost")
        .env("GIT_COMMITTER_NAME", "Octryx")
        .env("GIT_COMMITTER_EMAIL", "octryx@localhost");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("git");
    assert!(
        out.status.success(),
        "git {args:?} falhou em {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn octryx_init(cwd: &Path) {
    let init = Command::new(octryx_bin())
        .current_dir(cwd)
        .args(["init"])
        .output()
        .unwrap();
    assert!(init.status.success(), "octryx init falhou");
}

fn linked_worktree_configured(
    base: &Path,
    extra_files: &[(&str, &str)],
    cfg: &OctryxConfig,
) -> PathBuf {
    let repo = base.join("main-repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    run_git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("README.md"), "fase4b e2e\n## Desenvolvimento\nEdite somente os arquivos do escopo autorizado.\ncargo test\n").unwrap();
    fs::write(repo.join("src/lib.rs"), "pub fn zero() -> i32 { 0 }\n").unwrap();
    run_git(&repo, &["add", "README.md", "src/lib.rs"]);
    for (rel, content) in extra_files {
        let p = repo.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
        run_git(&repo, &["add", rel]);
    }
    octryx_init(&repo);
    let toml_str = cfg.to_toml_string().unwrap();
    fs::write(repo.join("octryx.toml"), toml_str).unwrap();
    run_git(&repo, &["add", "octryx.toml"]);
    if repo.join(".gitignore").exists() {
        run_git(&repo, &["add", ".gitignore"]);
    }
    run_git(&repo, &["commit", "--quiet", "-m", "init"]);

    let wt = base.join("lead-wt");
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "lead-branch",
            wt.to_str().unwrap(),
        ],
    );
    wt
}

fn wait_for_non_empty_file(path: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timeout esperando arquivo {}", path.display());
}

fn wait_for_file_contains(path: &Path, needles: &[&str], timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    let mut last = String::new();
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(path) {
            if needles.iter().all(|n| raw.contains(n)) {
                return raw;
            }
            last = raw;
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    panic!(
        "timeout esperando {needles:?} em {}; conteúdo atual={last:?}",
        path.display()
    );
}

fn task_state_json(data_dir: &Path, cwd: &Path, task_id: &str) -> Value {
    let out = run_octryx(data_dir, cwd, &["task", "status", task_id, "--json"]);
    assert!(
        out.status.success(),
        "task status {task_id}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON de task status")
}

fn wait_for_task_status(
    data_dir: &Path,
    cwd: &Path,
    task_id: &str,
    expected: &[&str],
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    let mut last = Value::Null;
    while Instant::now() < deadline {
        let state = task_state_json(data_dir, cwd, task_id);
        let status = state["status"].as_str().unwrap_or_default();
        if expected.contains(&status) {
            return state;
        }
        last = state;
        std::thread::sleep(Duration::from_millis(60));
    }
    panic!("timeout esperando task '{task_id}' em {expected:?}; último estado={last:?}");
}

fn raw_rpc_call(data_dir: &Path, method: &str, params: Value) -> Value {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let sock = data_dir.join("octryxd.sock");
        let stream = UnixStream::connect(&sock).await.unwrap();
        let (r, mut w) = stream.into_split();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        w.write_all(line.as_bytes()).await.unwrap();
        w.flush().await.unwrap();

        let mut reader = TokioBufReader::new(r);
        let mut resp = String::new();
        reader.read_line(&mut resp).await.unwrap();
        serde_json::from_str(&resp).expect("JSON RPC")
    })
}

fn list_runs_cli(data_dir: &Path, cwd: &Path, all: bool) -> Vec<RunInfo> {
    let mut args = vec!["runs", "--json"];
    if all {
        args.insert(1, "--all");
    }
    let out = run_octryx(data_dir, cwd, &args);
    assert!(
        out.status.success(),
        "octryx runs falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON de runs")
}

struct McpProc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpProc {
    fn spawn(data_dir: &Path, cwd: &Path, token: &str) -> Self {
        let mut child = Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(data_dir)
            .arg("mcp")
            .current_dir(cwd)
            .env("OCTRYX_SESSION_TOKEN", token)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("octryx mcp");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut proc = Self {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 1,
        };
        let init = proc.call(
            "initialize",
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "c1-fase4b", "version": "0.1" }
            }),
        );
        assert!(init.get("result").is_some(), "initialize falhou: {init:?}");
        proc.notify("notifications/initialized", json!({}));
        proc
    }

    fn notify(&mut self, method: &str, params: Value) {
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        }))
        .unwrap();
        line.push('\n');
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap();
        line.push('\n');
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.flush().unwrap();

        let mut resp_line = String::new();
        self.stdout.read_line(&mut resp_line).unwrap();
        serde_json::from_str(&resp_line).unwrap_or_else(|e| {
            panic!("resposta MCP inválida para {method}: {e}; linha={resp_line:?}")
        })
    }

    fn tool_call(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let resp = self.call(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        );
        assert!(resp.get("error").is_none(), "tools/call erro: {resp:?}");
        let result = &resp["result"];
        let is_err = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result["content"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("{}");
        let parsed = serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({ "raw": text }));
        (is_err, parsed)
    }

    fn close(&mut self) {
        self.stdin.take();
        let _ = self.child.wait();
    }
}

impl Drop for McpProc {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn setup_deterministic_scripts(
    aux: &Path,
    verdict_kind: &str,
    keep_checkpoints: bool,
) -> (OctryxConfig, PathBuf, PathBuf, PathBuf) {
    let token_dir = aux.join("tokens");
    let briefing_log = aux.join("briefing.log");
    fs::create_dir_all(&token_dir).unwrap();

    // Agente falso compatível com claude-code / codex / pty-generic para fluxos determinísticos.
    let agent_sh = aux.join("fake_agent.py");
    let agent_body = format!(
        r##"#!/usr/bin/env python3
import json, os, socket, sys

tok = os.environ.get("OCTRYX_SESSION_TOKEN", "")
data_dir = os.environ.get("OCTRYX_DATA_DIR", "")
tok_dir = {tok_dir:?}
briefing_log = {briefing_log:?}

os.makedirs(tok_dir, exist_ok=True)
name = os.path.basename(os.getcwd())
with open(os.path.join(tok_dir, name + ".tok"), "w") as f:
    f.write(tok)

def rpc(method, params):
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
for line in sys.stdin:
    with open(briefing_log, "a") as bf:
        bf.write(f"[{{name}}] {{line}}")
    if not handoff_done and "[octryx]" in line and "Use read_inbox" in line:
        items = rpc("inbox.read", {{"token": tok, "max": 10}}).get("result", {{}}).get("items", [])
        for it in items:
            if "handoff" in it.get("body", "").lower():
                rpc("inbox.ack", {{"token": tok, "message_ids": [it["message_id"]]}})
                os.makedirs(".octryx", exist_ok=True)
                with open(".octryx/handoff.md", "w") as hf:
                    hf.write(f"# Handoff {{name}}\nEstado salvo antes da pausa.\n")
                rpc("agent.handoff_done", {{"token": tok, "path": ".octryx/handoff.md"}})
                handoff_done = True
                break
"##,
        tok_dir = token_dir.display().to_string(),
        briefing_log = briefing_log.display().to_string(),
    );
    write_exec_script(&agent_sh, &agent_body);

    let rev_sh = aux.join("fake_reviewer.sh");
    let verdict_json = json!({
        "verdict": verdict_kind,
        "summary": "Revisão determinística Fase 4b.",
        "items": []
    });
    let rev_body = format!(
        "#!/bin/sh\necho '{}'\n",
        serde_json::to_string(&verdict_json).unwrap()
    );
    write_exec_script(&rev_sh, &rev_body);

    let mut cfg = OctryxConfig::default();
    cfg.notify.command.clear();
    cfg.pause.grace_seconds = 3;
    cfg.pause.keep_checkpoints = keep_checkpoints;
    cfg.roles.reviewer.profile = "fake_rev".to_string();
    cfg.guardrails.max_rounds = 3;
    cfg.agents.insert(
        "fake".to_string(),
        AgentProfile {
            command: agent_sh.display().to_string(),
            adapter: "pty-generic".to_string(),
            model: None,
            effort: None,
            env_allow: vec!["PATH".to_string()],
            sandbox_writable: Vec::new(),
        },
    );
    cfg.agents.insert(
        "lead_alt".to_string(),
        AgentProfile {
            command: agent_sh.display().to_string(),
            adapter: "claude-code".to_string(),
            model: None,
            effort: None,
            env_allow: vec!["PATH".to_string()],
            sandbox_writable: Vec::new(),
        },
    );
    cfg.agents.insert(
        "fake_rev".to_string(),
        AgentProfile {
            command: rev_sh.display().to_string(),
            adapter: "claude-code".to_string(),
            model: None,
            effort: None,
            env_allow: vec!["PATH".to_string()],
            sandbox_writable: Vec::new(),
        },
    );

    (cfg, token_dir, briefing_log, rev_sh)
}

fn spawn_fake_lead(data_dir: &Path, cwd: &Path, token_dir: &Path) -> (String, String) {
    let tok_file = token_dir.join("lead-wt.tok");
    let out = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(["spawn", "fake", "--role", "lead", "--workdir"])
        .arg(cwd)
        .env("TERM", "xterm-256color")
        .env("LANG", "en_US.UTF-8")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "spawn fake lead: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let session_id = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(1)
        .expect("id da sessão")
        .to_string();
    let token = wait_for_non_empty_file(&tok_file, Duration::from_secs(4));
    (session_id, token)
}

#[test]
fn pause_mid_round_resume_cli_and_end_manages_checkpoints() {
    let data = tempfile::Builder::new()
        .prefix("ox4bp")
        .tempdir_in("/tmp")
        .unwrap();
    let base = TempDir::new().unwrap();
    let aux = TempDir::new().unwrap();
    let data_dir = data.path();

    let (cfg, token_dir, briefing_log, _) =
        setup_deterministic_scripts(aux.path(), "approved", false);
    let cwd = linked_worktree_configured(base.path(), &[], &cfg);

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
    let run_id = format!("run-{lead_id}");
    let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);

    let (is_err, created) = lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "TASK-E2E-1",
                "goal": "Implementar feature com pausa e retomada",
                "acceptance": ["src/lib.rs alterado e aprovado"],
                "allowed_paths": ["src/**"],
                "checks": ["true"],
            }
        }),
    );
    assert!(!is_err, "create_task falhou: {created:?}");

    let (is_err, sp_val) = lead_mcp.tool_call(
        "spawn_agent",
        json!({
            "profile": "fake",
            "task_id": "TASK-E2E-1",
            "prompt": "Edite src/lib.rs"
        }),
    );
    assert!(!is_err, "spawn_agent falhou: {sp_val:?}");
    let spawned: AgentSpawnResult = serde_json::from_value(sp_val).unwrap();
    let worker_wt = spawned.worktree.clone();
    let worker_tok_file = token_dir.join(format!(
        "{}.tok",
        worker_wt.file_name().unwrap().to_str().unwrap()
    ));
    let _worker_tok = wait_for_non_empty_file(&worker_tok_file, Duration::from_secs(4));

    // Worktree com alteração não commitada + mensagem pendente no inbox antes da pausa.
    fs::write(
        worker_wt.join("src/lib.rs"),
        "pub fn zero() -> i32 { 42 }\n",
    )
    .unwrap();
    let (is_err, msg_val) = lead_mcp.tool_call(
        "send",
        json!({
            "to": spawned.session_id,
            "kind": "info",
            "body": "Preservar mensagem pendente durante pausa CLI"
        }),
    );
    assert!(!is_err, "send falhou: {msg_val:?}");

    // `octryx pause` via CLI sem argumentos (escolhe a única run ACTIVE do cwd).
    let pause_out = run_octryx(data_dir, &cwd, &["pause"]);
    assert!(
        pause_out.status.success(),
        "octryx pause falhou: {}",
        String::from_utf8_lossy(&pause_out.stderr)
    );
    let runs_paused = list_runs_cli(data_dir, &cwd, false);
    assert_eq!(runs_paused.len(), 1);
    assert_eq!(runs_paused[0].run_id.as_str(), run_id);
    assert_eq!(runs_paused[0].status, RunStatus::Paused);
    let manifest = runs_paused[0]
        .manifest
        .as_ref()
        .expect("manifesto na pausa");
    assert_eq!(manifest.reason, PauseReason::UserPause);
    assert!(manifest.clean);
    assert!(!manifest.sessions.is_empty());
    assert!(manifest.sessions[0].checkpoint_ref.is_some());

    let refs_prefix = format!("refs/octryx/checkpoints/{run_id}/");
    let refs_on_pause = run_git(&cwd, &["for-each-ref", &refs_prefix]);
    assert!(
        !refs_on_pause.trim().is_empty(),
        "checkpoint refs ausentes após pausa"
    );

    lead_mcp.close();

    // Limpa arquivos de token e retoma mudando o perfil do lead (`lead_alt` via briefing K5).
    fs::write(token_dir.join("lead-wt.tok"), "").unwrap();
    fs::write(&worker_tok_file, "").unwrap();
    let res_rpc = raw_rpc_call(
        data_dir,
        METHOD_RUN_RESUME,
        json!({
            "run_id": run_id,
            "lead_profile": "lead_alt",
            "env": { "PATH": std::env::var("PATH").unwrap_or_default() },
            "cols": 80,
            "rows": 24,
        }),
    );
    assert!(
        res_rpc.get("error").is_none(),
        "run.resume falhou: {res_rpc:?}"
    );
    let resumed: RunResumeResult = serde_json::from_value(res_rpc["result"].clone()).unwrap();
    assert!(resumed.divergences.is_empty());

    let new_lead_tok =
        wait_for_non_empty_file(&token_dir.join("lead-wt.tok"), Duration::from_secs(4));
    let new_worker_tok = wait_for_non_empty_file(&worker_tok_file, Duration::from_secs(4));

    // Notifica SessionStart do novo lead (`lead_alt` adapter claude-code) para disparar briefing inicial.
    let hook_res = raw_rpc_call(
        data_dir,
        "hook.report",
        json!({
            "token": new_lead_tok,
            "harness": "claude-code",
            "event": "SessionStart",
            "payload": { "source": "startup" }
        }),
    );
    assert!(hook_res.get("error").is_none(), "hook falhou: {hook_res:?}");

    // Briefing de retomada foi entregue e registrado em .octryx/resume-briefing.md.
    assert!(cwd.join(".octryx/resume-briefing.md").is_file());
    wait_for_file_contains(
        &briefing_log,
        &["[octryx] Briefing de retomada"],
        Duration::from_secs(4),
    );

    // Mensagem pendente anterior à pausa foi reentregue ao novo worker via MCP `read_inbox`.
    let mut worker_mcp = McpProc::spawn(data_dir, &worker_wt, &new_worker_tok);
    let (is_err, inbox_val) = worker_mcp.tool_call("read_inbox", json!({ "max": 10 }));
    assert!(!is_err, "read_inbox falhou: {inbox_val:?}");
    let items = inbox_val["items"].as_array().unwrap();
    assert!(
        items.iter().any(|it| {
            it["body"]
                .as_str()
                .is_some_and(|b| b.contains("Preservar mensagem pendente durante pausa CLI"))
        }),
        "inbox após retomada: {items:?}"
    );
    worker_mcp.close();

    // Alteração pré-pausa no worktree foi preservada e segue até APPROVED ao commitar.
    assert_eq!(
        fs::read_to_string(worker_wt.join("src/lib.rs")).unwrap(),
        "pub fn zero() -> i32 { 42 }\n"
    );
    run_git(&worker_wt, &["add", "src/lib.rs"]);
    run_git_with_env(
        &worker_wt,
        &[
            "commit",
            "--quiet",
            "-m",
            "[TASK-E2E-1] concluída após retomada",
        ],
        &[
            ("OCTRYX_SESSION_TOKEN", &new_worker_tok),
            ("OCTRYX_DATA_DIR", data_dir.to_str().unwrap()),
        ],
    );
    let st = wait_for_task_status(
        data_dir,
        &cwd,
        "TASK-E2E-1",
        &["APPROVED"],
        Duration::from_secs(12),
    );
    assert_eq!(st["status"], "APPROVED");

    // `octryx end <run>` com `keep_checkpoints = false` encerra e apaga as refs de checkpoint.
    let end_out = run_octryx(data_dir, &cwd, &["end", &run_id]);
    assert!(
        end_out.status.success(),
        "octryx end falhou: {}",
        String::from_utf8_lossy(&end_out.stderr)
    );
    assert!(list_runs_cli(data_dir, &cwd, false).is_empty());
    let runs_all = list_runs_cli(data_dir, &cwd, true);
    assert_eq!(runs_all[0].status, RunStatus::Ended);
    let refs_after = run_git(&cwd, &["for-each-ref", &refs_prefix]);
    assert!(
        refs_after.trim().is_empty(),
        "refs de checkpoint deveriam ser removidas com keep_checkpoints=false: {refs_after}"
    );

    let exit = daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(exit.success());
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos no grupo {daemon_pid}"
    );
}

#[test]
fn end_with_keep_checkpoints_true_retains_refs() {
    let data = tempfile::Builder::new()
        .prefix("ox4bk")
        .tempdir_in("/tmp")
        .unwrap();
    let base = TempDir::new().unwrap();
    let aux = TempDir::new().unwrap();
    let data_dir = data.path();

    let (cfg, token_dir, _, _) = setup_deterministic_scripts(aux.path(), "approved", true);
    let cwd = linked_worktree_configured(base.path(), &[], &cfg);

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
    let run_id = format!("run-{lead_id}");
    let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);
    lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "TASK-KEEP-1",
                "goal": "Manter checkpoint ref após /end",
                "acceptance": ["ok"],
                "allowed_paths": ["src/**"],
            }
        }),
    );

    let pause_out = run_octryx(data_dir, &cwd, &["pause"]);
    assert!(pause_out.status.success());

    let refs_prefix = format!("refs/octryx/checkpoints/{run_id}/");
    assert!(
        !run_git(&cwd, &["for-each-ref", &refs_prefix])
            .trim()
            .is_empty()
    );

    // Encerra a run via CLI (`octryx end <run>`); refs devem permanecer com keep_checkpoints=true.
    let end_out = run_octryx(data_dir, &cwd, &["end", &run_id]);
    assert!(
        end_out.status.success(),
        "octryx end falhou: {}",
        String::from_utf8_lossy(&end_out.stderr)
    );
    let refs_after = run_git(&cwd, &["for-each-ref", &refs_prefix]);
    assert!(
        !refs_after.trim().is_empty(),
        "keep_checkpoints=true deve preservar refs de checkpoint"
    );

    lead_mcp.close();
    let exit = daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(exit.success());
    assert!(!process_group_exists(daemon_pid));
}

#[test]
fn sigkill_daemon_recovers_state_and_resumes_through_cli() {
    recover_at("IN_PROGRESS");
}

#[test]
fn crash_after_submit_replays_checks_once() {
    recover_at("CHECKING");
}
#[test]
fn crash_during_review_keeps_submission() {
    recover_at("REVIEWING");
}
#[test]
fn crash_during_pause_restores_checkpoint() {
    recover_at("PAUSING");
}

fn recover_at(stage: &str) {
    let data = tempfile::Builder::new()
        .prefix("ox4bs")
        .tempdir_in("/tmp")
        .unwrap();
    let base = TempDir::new().unwrap();
    let aux = TempDir::new().unwrap();
    let data_dir = data.path();

    let (cfg, token_dir, _, _) = setup_deterministic_scripts(aux.path(), "approved", false);
    if stage == "REVIEWING" {
        let script = aux.path().join("fake_reviewer.sh");
        let body = fs::read_to_string(&script).unwrap();
        write_exec_script(
            &script,
            &body.replacen("#!/bin/sh", "#!/bin/sh\nsleep 2", 1),
        );
    }
    let cwd = linked_worktree_configured(base.path(), &[], &cfg);

    let mut daemon1 = spawn_daemon(data_dir);
    let daemon1_pid = daemon1.pid();

    let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
    let run_id = format!("run-{lead_id}");
    let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);

    let (is_err, _) = lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "TASK-CRASH-CLI",
                "goal": "Recuperação pós kill -9 via CLI",
                "acceptance": ["arquivo e inbox preservados"],
                "allowed_paths": ["src/**"],
                "checks": [if stage=="CHECKING" {"sleep 2"}else{"true"}],
            }
        }),
    );
    assert!(!is_err);
    let (is_err, sp_val) = lead_mcp.tool_call(
        "spawn_agent",
        json!({
            "profile": "fake",
            "task_id": "TASK-CRASH-CLI",
            "prompt": "Trabalhe em src/lib.rs"
        }),
    );
    assert!(!is_err);
    let spawned: AgentSpawnResult = serde_json::from_value(sp_val).unwrap();
    let worker_wt = spawned.worktree.clone();
    let worker_tok_file = token_dir.join(format!(
        "{}.tok",
        worker_wt.file_name().unwrap().to_str().unwrap()
    ));
    let worker_tok = wait_for_non_empty_file(&worker_tok_file, Duration::from_secs(4));

    fs::write(
        worker_wt.join("src/lib.rs"),
        "pub fn zero() -> i32 { 77 }\n",
    )
    .unwrap();
    let (is_err, msg_val) = lead_mcp.tool_call(
        "send",
        json!({
            "to": spawned.session_id,
            "kind": "info",
            "body": "Mensagem pendente sobrevive ao kill -9"
        }),
    );
    assert!(!is_err, "send falhou: {msg_val:?}");
    lead_mcp.close();

    let submitted = matches!(stage, "CHECKING" | "REVIEWING");
    if submitted {
        run_git(&worker_wt, &["add", "src/lib.rs"]);
        run_git_with_env(
            &worker_wt,
            &["commit", "--quiet", "-m", "[TASK-CRASH-CLI] explicit"],
            &[
                ("OCTRYX_SESSION_TOKEN", &worker_tok),
                ("OCTRYX_DATA_DIR", data_dir.to_str().unwrap()),
            ],
        );
        wait_for_task_status(
            data_dir,
            &cwd,
            "TASK-CRASH-CLI",
            &[stage],
            Duration::from_secs(8),
        );
    } else if stage == "PAUSING" {
        let response = raw_rpc_call(
            data_dir,
            "run.pause",
            json!({"token":lead_token,"reason":"user_pause"}),
        );
        assert_eq!(response["result"]["status"], "PAUSING");
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let events = raw_rpc_call(
                data_dir,
                "events.list",
                json!({"filter":format!("runs.{run_id}.pausing"),"limit":1}),
            );
            if events["result"].as_array().is_some_and(|v| !v.is_empty()) {
                break;
            }
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // `kill -9` no daemon e remoção de `runs/` para provar reconstrução pelo log.
    daemon1.kill_sigkill();
    wait_for_pid_dead(daemon1_pid, Duration::from_secs(4));
    let runs_dir = data_dir.join("runs");
    if runs_dir.exists() {
        fs::remove_dir_all(&runs_dir).unwrap();
    }

    let mut daemon2 = spawn_daemon(data_dir);
    let daemon2_pid = daemon2.pid();

    let runs = list_runs_cli(data_dir, &cwd, true);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id.as_str(), run_id);
    assert_eq!(runs[0].status, RunStatus::Paused);
    let manifest = runs[0].manifest.as_ref().expect("manifesto reconstruído");
    assert_eq!(manifest.reason, PauseReason::DaemonCrash);
    assert!(!manifest.clean);

    fs::write(token_dir.join("lead-wt.tok"), "").unwrap();
    fs::write(&worker_tok_file, "").unwrap();
    let res_rpc = raw_rpc_call(
        data_dir,
        METHOD_RUN_RESUME,
        json!({
            "run_id": run_id,
            "env": { "PATH": std::env::var("PATH").unwrap_or_default() },
            "cols": 80,
            "rows": 24,
        }),
    );
    assert!(res_rpc.get("error").is_none(), "resume: {res_rpc:?}");
    let _new_lead_tok =
        wait_for_non_empty_file(&token_dir.join("lead-wt.tok"), Duration::from_secs(4));
    let new_worker_tok = wait_for_non_empty_file(&worker_tok_file, Duration::from_secs(4));

    let mut worker_mcp = McpProc::spawn(data_dir, &worker_wt, &new_worker_tok);
    let (is_err, inbox_val) = worker_mcp.tool_call("read_inbox", json!({ "max": 10 }));
    assert!(!is_err);
    assert!(inbox_val["items"].as_array().unwrap().iter().any(|it| {
        it["body"]
            .as_str()
            .is_some_and(|b| b.contains("Mensagem pendente sobrevive ao kill -9"))
    }));
    worker_mcp.close();

    assert_eq!(
        fs::read_to_string(worker_wt.join("src/lib.rs")).unwrap(),
        "pub fn zero() -> i32 { 77 }\n"
    );
    if !submitted {
        run_git(&worker_wt, &["add", "src/lib.rs"]);
        run_git_with_env(
            &worker_wt,
            &["commit", "--quiet", "-m", "[TASK-CRASH-CLI] recuperado"],
            &[
                ("OCTRYX_SESSION_TOKEN", &new_worker_tok),
                ("OCTRYX_DATA_DIR", data_dir.to_str().unwrap()),
            ],
        );
    }
    wait_for_task_status(
        data_dir,
        &cwd,
        "TASK-CRASH-CLI",
        &["APPROVED"],
        Duration::from_secs(12),
    );

    let events = raw_rpc_call(
        data_dir,
        "events.list",
        json!({"filter":"tasks.TASK-CRASH-CLI.submitted","limit":10}),
    );
    assert_eq!(events["result"].as_array().unwrap().len(), 1);
    let end_out = run_octryx(data_dir, &cwd, &["end", &run_id]);
    assert!(
        end_out.status.success(),
        "octryx end falhou: {}",
        String::from_utf8_lossy(&end_out.stderr)
    );

    let exit = daemon2.terminate_gracefully(Duration::from_secs(5));
    assert!(exit.success());
    assert!(!process_group_exists(daemon2_pid));
}

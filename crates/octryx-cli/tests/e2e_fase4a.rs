//! Ponta a ponta da Fase 4a (TASK-C1):
//! - Determinísticos (X1, X2, X3):
//!   1. Ciclo completo `checks.failed` -> `changes_requested` -> `approved` + `task show` + `[notify]`
//!   2. Guardrail `max_rounds` -> `ESCALATED` + kill switch `octryx stop --all` -> `BLOCKED` + zero órfãos
//!   3. Autorização estrita do worker (não cria task, não spawna agente, não aprova/muta estado)
//! - Real (`#[ignore]`, X4, X5): worker `codex` (permissões normais) + revisor oneshot `claude`
//!   contra `octryxd` real em worktree gerenciado, validando `shasum` antes e depois.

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
    AgentSpawnResult, AttachFrame, ERR_FORBIDDEN, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE,
    METHOD_SESSION_ATTACH, METHOD_TASK_SIGNAL,
};
use octryx_core::{AgentProfile, OctryxConfig};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader};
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

fn run_octryx_with_env(
    data_dir: &Path,
    cwd: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> std::process::Output {
    let mut cmd = Command::new(octryx_bin());
    cmd.arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("octryx")
}

fn spawn_daemon(data_dir: &Path) -> ChildGuard {
    spawn_daemon_with_env(data_dir, &[])
}

fn spawn_daemon_with_env(data_dir: &Path, envs: &[(&str, &str)]) -> ChildGuard {
    let log = fs::File::create(data_dir.join("octryxd.log")).unwrap();
    let mut cmd = Command::new(octryxd_bin());
    cmd.arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let child = cmd.spawn().expect("octryxd");
    let guard = ChildGuard::new(child);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if run_octryx(data_dir, data_dir, &["status"]).status.success() {
            return guard;
        }
        assert!(Instant::now() < deadline, "octryxd não ficou pronto");
        std::thread::sleep(Duration::from_millis(25));
    }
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

fn linked_worktree_configured(
    base: &Path,
    extra_files: &[(&str, &str)],
    cfg: &OctryxConfig,
) -> PathBuf {
    let repo = base.join("main-repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    run_git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("README.md"), "fase4a e2e\n## Desenvolvimento\nEdite somente os arquivos do escopo autorizado.\ncargo test\n").unwrap();
    fs::write(repo.join("src/app.txt"), "initial\n").unwrap();
    run_git(&repo, &["add", "README.md", "src/app.txt"]);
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

fn octryx_init(cwd: &Path) {
    let init = Command::new(octryx_bin())
        .current_dir(cwd)
        .args(["init"])
        .output()
        .unwrap();
    assert!(init.status.success(), "octryx init falhou");
}

fn all_events(data_dir: &Path, cwd: &Path) -> Vec<Value> {
    let out = run_octryx(
        data_dir,
        cwd,
        &[
            "events", "list", "--filter", ">", "--json", "--limit", "500",
        ],
    );
    assert!(
        out.status.success(),
        "events list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("JSON de eventos")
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
        std::thread::sleep(Duration::from_millis(80));
    }
    let evs = all_events(data_dir, cwd);
    panic!(
        "timeout esperando task '{task_id}' em {expected:?}; último estado={last:?}; eventos={evs:?}"
    );
}

fn wait_for_event(
    data_dir: &Path,
    cwd: &Path,
    event_type: &str,
    min_seq: u64,
    timeout: Duration,
) -> Value {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        for (idx, ev) in all_events(data_dir, cwd).into_iter().enumerate() {
            let order = (idx + 1) as u64;
            let ty = ev["type"].as_str().or_else(|| ev["event_type"].as_str());
            if order > min_seq && ty == Some(event_type) {
                return ev;
            }
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    let evs = all_events(data_dir, cwd);
    panic!("timeout esperando evento '{event_type}' (min_seq={min_seq}); eventos={evs:?}");
}

fn max_event_seq(data_dir: &Path, cwd: &Path) -> u64 {
    all_events(data_dir, cwd).len() as u64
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
                "clientInfo": { "name": "c1-fase4a", "version": "0.1" }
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

        let mut resp = String::new();
        self.stdout.read_line(&mut resp).unwrap();
        serde_json::from_str(&resp).expect("JSON válido do MCP")
    }

    fn tools_list(&mut self) -> Vec<String> {
        let resp = self.call("tools/list", json!({}));
        resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    fn tool_call(&mut self, name: &str, arguments: Value) -> (bool, Value) {
        let resp = self.call(
            "tools/call",
            json!({
                "name": name,
                "arguments": arguments,
            }),
        );
        let result = &resp["result"];
        let is_err = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result["content"][0]["text"].as_str().unwrap_or("{}");
        let parsed: Value = serde_json::from_str(text).unwrap_or_else(|_| json!({ "raw": text }));
        (is_err, parsed)
    }

    fn close(mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

impl Drop for McpProc {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Instala scripts falsos (session sleeper que salva seu token por `OCTRYX_SESSION_ID`,
/// gravador de notificações e fake `claude` oneshot reviewer) em `aux_dir`.
fn setup_deterministic_scripts(
    aux_dir: &Path,
    verdicts: &[&str],
    max_rounds: u32,
) -> (OctryxConfig, PathBuf, PathBuf) {
    let token_dir = aux_dir.join("tokens");
    fs::create_dir_all(&token_dir).unwrap();

    let sleeper = aux_dir.join("fake-agent.py");
    write_exec_script(
        &sleeper,
        &format!(
            r#"#!/usr/bin/env python3
import os, signal, time
tok_dir = {tok_dir:?}
tok = os.environ.get("OCTRYX_SESSION_TOKEN", "")
dest = os.path.join(tok_dir, f"{{os.path.basename(os.getcwd())}}.tok")
with open(dest, "w", encoding="utf-8") as f:
    f.write(tok)
stop = False
def handle(_sig, _frame):
    global stop
    stop = True
signal.signal(signal.SIGTERM, handle)
signal.signal(signal.SIGINT, handle)
while not stop:
    time.sleep(0.1)
"#,
            tok_dir = token_dir.display().to_string()
        ),
    );

    let notify_log = aux_dir.join("notify.log");
    let notify_script = aux_dir.join("fake-notify.py");
    write_exec_script(
        &notify_script,
        &format!(
            r#"#!/usr/bin/env python3
import json, sys
with open({:?}, "a", encoding="utf-8") as f:
    f.write(json.dumps({{"title": sys.argv[1] if len(sys.argv) > 1 else "", "message": sys.argv[2] if len(sys.argv) > 2 else ""}}) + "\n")
"#,
            notify_log.display().to_string()
        ),
    );

    let review_state = aux_dir.join("review_count.txt");
    let verdicts_json = serde_json::to_string(verdicts).unwrap();
    let fake_claude = aux_dir.join("fake-claude.py");
    write_exec_script(
        &fake_claude,
        &format!(
            r#"#!/usr/bin/env python3
import json, os
state_path = {state:?}
verdicts = {verdicts}
idx = 0
if os.path.exists(state_path):
    with open(state_path, "r", encoding="utf-8") as f:
        idx = int(f.read().strip() or "0")
with open(state_path, "w", encoding="utf-8") as f:
    f.write(str(idx + 1))

kind = verdicts[min(idx, len(verdicts) - 1)]
if kind == "approved":
    out = {{
        "type": "result",
        "structured_output": {{
            "verdict": "approved",
            "summary": f"Revisao {{idx + 1}} aprovada",
            "items": []
        }}
    }}
else:
    out = {{
        "type": "result",
        "structured_output": {{
            "verdict": "changes_requested",
            "summary": f"Ajustar item na revisao {{idx + 1}}",
            "items": [{{
                "file": "src/app.txt",
                "issue": "Conteudo ainda precisa de ajustado_final",
                "severity": "high",
                "acceptance_ref": 1,
                "suggestion": "Atualize src/app.txt com ajustado_final"
            }}]
        }}
    }}
print(json.dumps(out))
"#,
            state = review_state.display().to_string(),
            verdicts = verdicts_json
        ),
    );

    let mut cfg = OctryxConfig::default();
    cfg.guardrails.max_rounds = max_rounds;
    cfg.guardrails.same_failure_threshold = 5;
    cfg.notify.command = vec![
        notify_script.display().to_string(),
        "{title}".to_string(),
        "{message}".to_string(),
    ];
    cfg.notify.on = vec![
        "escalated".to_string(),
        "blocked".to_string(),
        "approved".to_string(),
    ];
    cfg.agents.get_mut("claude").unwrap().command = fake_claude.display().to_string();
    cfg.agents.insert(
        "fake".to_string(),
        AgentProfile {
            command: sleeper.display().to_string(),
            adapter: "pty-generic".to_string(),
            model: None,
            effort: None,
            env_allow: vec![
                "HOME".to_string(),
                "PATH".to_string(),
                "TERM".to_string(),
                "LANG".to_string(),
                "TMPDIR".to_string(),
                "TOKEN_OUT".to_string(),
            ],
            sandbox_writable: Vec::new(),
        },
    );
    (cfg, notify_log, token_dir)
}

#[test]
fn deterministic_cycle_checks_fail_changes_requested_then_approved_and_task_show() {
    let data = TempDir::new().unwrap();
    let base = TempDir::new().unwrap();
    let aux = TempDir::new().unwrap();
    let data_dir = data.path();

    let (cfg, notify_log, token_dir) =
        setup_deterministic_scripts(aux.path(), &["changes_requested", "approved"], 4);

    let check_script = aux.path().join("check-app.sh");
    write_exec_script(
        &check_script,
        r#"#!/bin/sh
set -e
if grep -q "checks_ok" src/app.txt; then
  exit 0
fi
echo "erro deterministico: falta checks_ok em src/app.txt" >&2
exit 1
"#,
    );

    let cwd = linked_worktree_configured(base.path(), &[], &cfg);

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
    let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);

    let (is_err, created) = lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "t-c1-x1",
                "goal": "Validar ciclo completo da Fase 4a",
                "acceptance": ["src/app.txt com checks_ok e ajustado_final"],
                "allowed_paths": ["src/**"],
                "checks": [check_script.display().to_string()]
            }
        }),
    );
    assert!(!is_err, "create_task falhou: {created:?}");

    let (is_err, spawned_val) = lead_mcp.tool_call(
        "spawn_agent",
        json!({
            "profile": "fake",
            "task_id": "t-c1-x1",
            "prompt": "Implemente t-c1-x1"
        }),
    );
    assert!(!is_err, "spawn_agent falhou: {spawned_val:?}");
    let spawned: AgentSpawnResult = serde_json::from_value(spawned_val).unwrap();
    let worker_id = spawned.session_id.as_str().to_string();
    let worker_wt = spawned.worktree;
    let worker_token = wait_for_non_empty_file(
        &token_dir.join(format!("{worker_id}.tok")),
        Duration::from_secs(4),
    );

    let in_prog = wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-x1",
        &["IN_PROGRESS"],
        Duration::from_secs(4),
    );
    assert_eq!(in_prog["round"], json!(1));
    assert!(
        worker_wt.join(".octryx/task.json").exists(),
        ".octryx/task.json ausente no worktree gerenciado"
    );

    let mut worker_mcp = McpProc::spawn(data_dir, &worker_wt, &worker_token);
    let worker_tools = worker_mcp.tools_list();
    assert!(worker_tools.iter().any(|t| t == "submit"));
    assert!(worker_tools.iter().any(|t| t == "report_progress"));

    let (is_err, prog) =
        worker_mcp.tool_call("report_progress", json!({ "note": "rodada 1 iniciada" }));
    assert!(!is_err, "report_progress falhou: {prog:?}");
    assert_eq!(
        task_state_json(data_dir, &cwd, "t-c1-x1")["status"],
        json!("IN_PROGRESS")
    );

    // Tentativa 1: commit sem checks_ok -> hook post-commit dispara checks que falham.
    let seq_before = max_event_seq(data_dir, &cwd);
    fs::write(worker_wt.join("src/app.txt"), "broken_content\n").unwrap();
    run_git(&worker_wt, &["add", "src/app.txt"]);
    run_git_with_env(
        &worker_wt,
        &["commit", "--quiet", "-m", "tentativa 1 quebrada"],
        &[
            ("OCTRYX_SESSION_TOKEN", &worker_token),
            ("OCTRYX_DATA_DIR", data_dir.to_str().unwrap()),
        ],
    );

    let failed_ev = wait_for_event(
        data_dir,
        &cwd,
        "checks.failed",
        seq_before,
        Duration::from_secs(6),
    );
    assert!(
        failed_ev["payload"]["results"][0]["output_tail"]
            .as_str()
            .unwrap_or_default()
            .contains("falta checks_ok")
    );
    let feedback_1 = fs::read_to_string(worker_wt.join(".octryx/feedback.md")).unwrap();
    assert!(
        feedback_1.contains("falta checks_ok"),
        "feedback.md após check falho: {feedback_1}"
    );
    assert_eq!(
        task_state_json(data_dir, &cwd, "t-c1-x1")["status"],
        json!("IN_PROGRESS")
    );

    // Verifica entrega do feedback na inbox do worker.
    let (is_err, inbox_val) = worker_mcp.tool_call("read_inbox", json!({ "max": 20 }));
    assert!(!is_err);
    let msgs = inbox_val["items"].as_array().unwrap();
    assert!(
        msgs.iter()
            .any(|m| m["body"].as_str().unwrap_or("").contains("feedback.md")),
        "esperava notificação de feedback na inbox: {msgs:?}"
    );

    // Tentativa 2: checks passam, mas fake claude devolve `changes_requested` -> rodada 2 + feedback.
    let seq_before = max_event_seq(data_dir, &cwd);
    fs::write(worker_wt.join("src/app.txt"), "checks_ok rascunho\n").unwrap();
    run_git(&worker_wt, &["add", "src/app.txt"]);
    run_git(&worker_wt, &["commit", "--quiet", "-m", "tentativa 2"]);
    let (is_err, sub2) = worker_mcp.tool_call("submit", json!({ "summary": "corrige checks" }));
    assert!(!is_err, "submit falhou: {sub2:?}");

    let verdict_ev_1 = wait_for_event(
        data_dir,
        &cwd,
        "changes_requested",
        seq_before,
        Duration::from_secs(8),
    );
    assert_eq!(
        verdict_ev_1["payload"]["verdict"]["verdict"],
        json!("changes_requested")
    );
    let after_cr = wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-x1",
        &["IN_PROGRESS"],
        Duration::from_secs(5),
    );
    assert_eq!(after_cr["round"], json!(3));
    let feedback_2 = fs::read_to_string(worker_wt.join(".octryx/feedback.md")).unwrap();
    assert!(
        feedback_2.contains("ajustado_final"),
        "feedback.md após changes_requested: {feedback_2}"
    );

    // Tentativa 3: `octryx signal` + commit final -> checks passam -> fake claude devolve `approved`.
    let sig_out = run_octryx_with_env(
        data_dir,
        &worker_wt,
        &["signal", "progress", "--note", "aplicando ajustado_final"],
        &[("OCTRYX_SESSION_TOKEN", &worker_token)],
    );
    assert!(sig_out.status.success());

    fs::write(worker_wt.join("src/app.txt"), "checks_ok ajustado_final\n").unwrap();
    run_git(&worker_wt, &["add", "src/app.txt"]);
    run_git_with_env(
        &worker_wt,
        &["commit", "--quiet", "-m", "entrega final aprovada"],
        &[
            ("OCTRYX_SESSION_TOKEN", &worker_token),
            ("OCTRYX_DATA_DIR", data_dir.to_str().unwrap()),
        ],
    );

    let approved = wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-x1",
        &["APPROVED"],
        Duration::from_secs(8),
    );
    assert_eq!(approved["status"], json!("APPROVED"));

    // Notificação configurada em [notify] executou para `approved`.
    let notify_txt = wait_for_file_contains(&notify_log, &["t-c1-x1"], Duration::from_secs(3));
    assert!(
        notify_txt.contains("t-c1-x1"),
        "notify.log esperado conter t-c1-x1, veio: {notify_txt}"
    );

    // `octryx task show` (texto e --json) reflete rodada, último check e veredito.
    let show_text = run_octryx(data_dir, &cwd, &["task", "show", "t-c1-x1"]);
    assert!(show_text.status.success());
    let stdout_txt = String::from_utf8_lossy(&show_text.stdout);
    assert!(stdout_txt.contains("status: APPROVED"), "{stdout_txt}");
    assert!(
        stdout_txt.contains("último check (checks.passed):"),
        "{stdout_txt}"
    );
    assert!(
        stdout_txt.contains("último veredito (approved):"),
        "{stdout_txt}"
    );
    assert!(stdout_txt.contains("revisor: claude"), "{stdout_txt}");

    let show_json_out = run_octryx(data_dir, &cwd, &["task", "show", "t-c1-x1", "--json"]);
    assert!(show_json_out.status.success());
    let show_json: Value = serde_json::from_slice(&show_json_out.stdout).unwrap();
    assert_eq!(show_json["state"]["status"], json!("APPROVED"));

    worker_mcp.close();
    lead_mcp.close();
    assert!(
        run_octryx(data_dir, &cwd, &["kill", &worker_id])
            .status
            .success()
    );
    assert!(
        run_octryx(data_dir, &cwd, &["kill", &lead_id])
            .status
            .success()
    );
    assert!(
        daemon
            .terminate_gracefully(Duration::from_secs(5))
            .success()
    );
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos do grupo {daemon_pid}"
    );
}

#[test]
fn deterministic_max_rounds_escalates_and_stop_all_blocks_with_notification() {
    let data = TempDir::new().unwrap();
    let base = TempDir::new().unwrap();
    let aux = TempDir::new().unwrap();
    let data_dir = data.path();

    // `max_rounds = 1` e revisor sempre devolve `changes_requested` -> escala para `ESCALATED`.
    let (cfg, notify_log, token_dir) =
        setup_deterministic_scripts(aux.path(), &["changes_requested"], 1);
    let check_ok = aux.path().join("check-ok.sh");
    write_exec_script(&check_ok, "#!/bin/sh\nexit 0\n");

    let cwd = linked_worktree_configured(base.path(), &[], &cfg);

    let mut daemon = spawn_daemon(data_dir);

    let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
    let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);

    // Task 1: estoura `max_rounds = 1` -> `ESCALATED` + notificação.
    let (is_err, res) = lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "t-c1-esc",
                "goal": "Testar escalonamento por max_rounds",
                "acceptance": ["passa check"],
                "allowed_paths": ["src/**"],
                "checks": [check_ok.display().to_string()],
                "limits": { "max_rounds": 1, "max_minutes": 45, "max_total_minutes": 120 }
            }
        }),
    );
    assert!(!is_err, "{res:?}");

    let (is_err, sp1) = lead_mcp.tool_call(
        "spawn_agent",
        json!({ "profile": "fake", "task_id": "t-c1-esc" }),
    );
    assert!(!is_err, "{sp1:?}");
    let sp1: AgentSpawnResult = serde_json::from_value(sp1).unwrap();
    let w1_id = sp1.session_id.as_str().to_string();
    let w1_tok = wait_for_non_empty_file(
        &token_dir.join(format!("{w1_id}.tok")),
        Duration::from_secs(4),
    );
    wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-esc",
        &["IN_PROGRESS"],
        Duration::from_secs(4),
    );

    fs::write(sp1.worktree.join("src/app.txt"), "alteracao 1\n").unwrap();
    run_git(&sp1.worktree, &["add", "src/app.txt"]);
    run_git_with_env(
        &sp1.worktree,
        &["commit", "--quiet", "-m", "rodada 1"],
        &[
            ("OCTRYX_SESSION_TOKEN", &w1_tok),
            ("OCTRYX_DATA_DIR", data_dir.to_str().unwrap()),
        ],
    );

    let esc = wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-esc",
        &["ESCALATED"],
        Duration::from_secs(8),
    );
    assert_eq!(esc["status"], json!("ESCALATED"));

    // Task 2: ativa em `IN_PROGRESS` e interrompida por `octryx stop --all` -> `BLOCKED` + `[notify]`.
    let (is_err, res2) = lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "t-c1-stop",
                "goal": "Testar kill switch stop --all",
                "acceptance": ["interrompida"],
                "allowed_paths": ["docs/**"],
                "checks": [check_ok.display().to_string()]
            }
        }),
    );
    assert!(!is_err, "{res2:?}");
    let (is_err, sp2) = lead_mcp.tool_call(
        "spawn_agent",
        json!({ "profile": "fake", "task_id": "t-c1-stop" }),
    );
    assert!(!is_err, "{sp2:?}");
    let sp2: AgentSpawnResult = serde_json::from_value(sp2).unwrap();
    let w2_id = sp2.session_id.as_str().to_string();
    wait_for_non_empty_file(
        &token_dir.join(format!("{w2_id}.tok")),
        Duration::from_secs(4),
    );
    wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-stop",
        &["IN_PROGRESS"],
        Duration::from_secs(4),
    );

    lead_mcp.close();

    let stop_out = run_octryx(data_dir, &cwd, &["stop", "--all"]);
    assert!(
        stop_out.status.success(),
        "octryx stop --all falhou: {}",
        String::from_utf8_lossy(&stop_out.stderr)
    );

    // O comando só volta depois que o daemon terminou; o próximo sobe com o estado preservado.
    assert!(!run_octryx(data_dir, &cwd, &["status"]).status.success());
    assert!(
        daemon
            .terminate_gracefully(Duration::from_secs(5))
            .success()
    );
    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let blocked = wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-stop",
        &["BLOCKED"],
        Duration::from_secs(5),
    );
    assert_eq!(blocked["status"], json!("BLOCKED"));

    let notify_txt = wait_for_file_contains(
        &notify_log,
        &["t-c1-esc", "t-c1-stop"],
        Duration::from_secs(4),
    );
    assert!(
        notify_txt.contains("t-c1-esc") && notify_txt.contains("t-c1-stop"),
        "esperava notificações para escalated e blocked, veio: {notify_txt}"
    );

    // Sessões ativas encerradas após stop --all.
    let sessions_out = run_octryx(data_dir, &cwd, &["sessions", "--json"]);
    assert!(sessions_out.status.success());
    let active_sessions: Vec<Value> = serde_json::from_slice(&sessions_out.stdout).unwrap();
    assert!(
        active_sessions.is_empty(),
        "não deveria haver sessões ativas após stop --all: {active_sessions:?} ({lead_id})"
    );

    assert!(
        daemon
            .terminate_gracefully(Duration::from_secs(5))
            .success()
    );
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos do grupo {daemon_pid}"
    );
}

#[test]
fn deterministic_worker_cannot_mutate_task_state_directly_or_approve() {
    let data = TempDir::new().unwrap();
    let base = TempDir::new().unwrap();
    let aux = TempDir::new().unwrap();
    let data_dir = data.path();

    let (cfg, _notify_log, token_dir) = setup_deterministic_scripts(aux.path(), &["approved"], 3);
    let cwd = linked_worktree_configured(base.path(), &[], &cfg);

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
    let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);

    let (is_err, res) = lead_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "t-c1-auth",
                "goal": "Testar fronteira de permissão do worker",
                "acceptance": ["aprovada apenas pelo Core"],
                "allowed_paths": ["src/**"],
                "checks": []
            }
        }),
    );
    assert!(!is_err, "{res:?}");
    let (is_err, sp) = lead_mcp.tool_call(
        "spawn_agent",
        json!({ "profile": "fake", "task_id": "t-c1-auth" }),
    );
    assert!(!is_err, "{sp:?}");
    let sp: AgentSpawnResult = serde_json::from_value(sp).unwrap();
    let worker_id = sp.session_id.as_str().to_string();
    let worker_tok = wait_for_non_empty_file(
        &token_dir.join(format!("{worker_id}.tok")),
        Duration::from_secs(4),
    );
    wait_for_task_status(
        data_dir,
        &cwd,
        "t-c1-auth",
        &["IN_PROGRESS"],
        Duration::from_secs(4),
    );

    // 1) Via MCP: worker não enxerga tools de lead nem tools de aprovação, e chamadas são negadas.
    let mut worker_mcp = McpProc::spawn(data_dir, &sp.worktree, &worker_tok);
    let tools = worker_mcp.tools_list();
    for forbidden in ["create_task", "spawn_agent", "approve", "record_verdict"] {
        assert!(
            !tools.iter().any(|t| t == forbidden),
            "worker não deveria listar '{forbidden}': {tools:?}"
        );
    }

    let (is_err, resp) = worker_mcp.tool_call(
        "create_task",
        json!({ "task": { "id": "t-forged", "goal": "x", "acceptance": ["x"], "allowed_paths": ["*"] } }),
    );
    assert!(is_err, "worker conseguiu chamar create_task: {resp:?}");

    let (is_err, resp) = worker_mcp.tool_call("spawn_agent", json!({ "profile": "fake" }));
    assert!(is_err, "worker conseguiu chamar spawn_agent: {resp:?}");

    // 2) Via RPC direto com token do worker: métodos de controle/mutação direta são bloqueados.
    let create_rpc = raw_rpc_call(
        data_dir,
        METHOD_AGENT_TASK_CREATE,
        json!({
            "token": worker_tok,
            "task": {
                "id": "t-forged-rpc",
                "goal": "forjado",
                "acceptance": ["nao pode"],
                "allowed_paths": ["src/**"]
            }
        }),
    );
    assert_eq!(create_rpc["error"]["code"], json!(ERR_FORBIDDEN));

    let spawn_rpc = raw_rpc_call(
        data_dir,
        METHOD_AGENT_SPAWN,
        json!({ "token": worker_tok, "profile": "fake" }),
    );
    assert_eq!(spawn_rpc["error"]["code"], json!(ERR_FORBIDDEN));

    // Commit inexistente via `task.signal` não pode avançar a task.
    let fake_submit = raw_rpc_call(
        data_dir,
        METHOD_TASK_SIGNAL,
        json!({
            "token": worker_tok,
            "signal": { "kind": "submitted", "commit": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef" }
        }),
    );
    assert!(
        fake_submit.get("error").is_some(),
        "commit inexistente não deveria ser aceito: {fake_submit:?}"
    );

    // Método inexistente ou sem permissão direta de aprovação não existe na RPC externa.
    let unknown_approve = raw_rpc_call(
        data_dir,
        "task.approve",
        json!({ "token": worker_tok, "task_id": "t-c1-auth" }),
    );
    assert!(unknown_approve.get("error").is_some());

    // `task.cancel` é exclusivo do ator `human` / controle externo; ainda assim confirmamos
    // que a task original permaneceu intacta em `IN_PROGRESS` durante as tentativas do worker.
    let _ = raw_rpc_call(data_dir, "task.get", json!({ "task_id": "t-c1-auth" }));
    assert_eq!(
        task_state_json(data_dir, &cwd, "t-c1-auth")["status"],
        json!("IN_PROGRESS")
    );

    worker_mcp.close();
    lead_mcp.close();
    assert!(
        run_octryx(data_dir, &cwd, &["kill", &worker_id])
            .status
            .success()
    );
    assert!(
        run_octryx(data_dir, &cwd, &["kill", &lead_id])
            .status
            .success()
    );
    assert!(
        daemon
            .terminate_gracefully(Duration::from_secs(5))
            .success()
    );
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos do grupo {daemon_pid}"
    );
}

// ---------------------------------------------------------------------------
// Teste real da Fase 4a (#[ignore], permissões normais, sem auto-aprovação)
// ---------------------------------------------------------------------------

struct ConfigGuard {
    path: PathBuf,
    original: Option<Vec<u8>>,
    existed: bool,
    before_sha: Option<String>,
}

impl ConfigGuard {
    fn snapshot(path: PathBuf) -> Self {
        let (existed, original, before_sha) = match fs::read(&path) {
            Ok(bytes) => {
                let sha = shasum_hex(&bytes);
                (true, Some(bytes), Some(sha))
            }
            Err(_) => (false, None, None),
        };
        Self {
            path,
            original,
            existed,
            before_sha,
        }
    }

    fn current_sha(&self) -> Option<String> {
        fs::read(&self.path).ok().map(|b| shasum_hex(&b))
    }

    fn restore_and_assert(&self) {
        if self.existed {
            if let Some(bytes) = &self.original {
                let _ = fs::write(&self.path, bytes);
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
        assert_eq!(
            self.current_sha(),
            self.before_sha,
            "shasum da config '{}' não voltou ao original",
            self.path.display()
        );
    }
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        if self.existed {
            if let Some(bytes) = &self.original {
                let _ = fs::write(&self.path, bytes);
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn shasum_hex(bytes: &[u8]) -> String {
    Command::new("shasum")
        .arg("-a")
        .arg("256")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(bytes)?;
            let out = child.wait_with_output()?;
            Ok(String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string())
        })
        .unwrap_or_default()
}

fn home_path(rel: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(rel)
}

fn harness_config_guards() -> Vec<ConfigGuard> {
    vec![
        ConfigGuard::snapshot(home_path(".claude.json")),
        ConfigGuard::snapshot(home_path(".codex/config.toml")),
        ConfigGuard::snapshot(home_path(".gemini/antigravity-cli/settings.json")),
    ]
}

fn require_harness(bin: &str) {
    let ok = Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(ok, "harness '{bin}' ausente no PATH");
}

fn strip_ansi(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    while let Some(&nc) = chars.peek() {
                        chars.next();
                        if ('@'..='~').contains(&nc) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(nc) = chars.next() {
                        if nc == '\x07' || (nc == '\x1b' && chars.peek() == Some(&'\\')) {
                            if nc == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\r' || (c.is_control() && c != '\n') {
            clean.push(' ');
        } else {
            clean.push(c);
        }
    }
    clean
}

fn send_attach_bytes(data_dir: &Path, session_id: &str, bytes: &[u8]) {
    let payload = bytes.to_vec();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let sock = data_dir.join("octryxd.sock");
        let stream = UnixStream::connect(&sock).await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut reader = TokioBufReader::new(r);

        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": METHOD_SESSION_ATTACH,
            "params": { "session_id": session_id, "cols": 120, "rows": 40 }
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        w.write_all(line.as_bytes()).await.unwrap();
        w.flush().await.unwrap();

        let mut resp_line = String::new();
        reader.read_line(&mut resp_line).await.unwrap();
        let resp: Value = serde_json::from_str(&resp_line).unwrap();
        assert!(resp.get("error").is_none(), "attach falhou: {resp:?}");

        w.write_all(&AttachFrame::Data(payload).encode())
            .await
            .unwrap();
        w.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(120)).await;
        w.write_all(&AttachFrame::Detach.encode()).await.unwrap();
        w.flush().await.unwrap();

        let mut drain = [0u8; 256];
        let _ = tokio::time::timeout(Duration::from_millis(300), reader.read(&mut drain)).await;
    });
}

/// Simula a confirmação humana no terminal (`octryx attach`) quando o `codex` com permissões
/// normais solicita autorização apenas para o `git add src/lib.rs` + `git commit` local dentro do
/// worktree temporário (o índice `.git/worktrees/...` fica fora da raiz do worktree).
fn maybe_confirm_codex_local_git_commit(
    data_dir: &Path,
    worker_id: &str,
    approved_offset: &mut usize,
    approved_count: &mut usize,
    last_approved_at: &mut Instant,
) -> bool {
    if *approved_count >= 2 || last_approved_at.elapsed() < Duration::from_secs(2) {
        return false;
    }
    let pty_path = data_dir
        .join("sessions")
        .join(worker_id)
        .join("pty.raw.log");
    let Ok(raw) = fs::read(&pty_path) else {
        return false;
    };
    let clean = strip_ansi(&raw);
    let tail = &clean[(*approved_offset).min(clean.len())..];
    let Some(rel_idx) = tail.rfind("Would you like to run the following command?") else {
        return false;
    };
    let after = &tail[rel_idx..];
    if !after.contains("Yes, proceed") || !after.contains("Press enter to confirm") {
        return false;
    }
    let after_cmd = after.split("› 1.").next().unwrap_or(after);
    let safe_git = after_cmd.contains("git add src/lib.rs") && after_cmd.contains("git commit");
    let forbidden = [
        " rm ", "&&rm ", ";rm ", "push", "reset", "--force", "curl", "wget", "..",
    ]
    .iter()
    .any(|bad| after_cmd.contains(bad));
    if safe_git && !forbidden {
        std::thread::sleep(Duration::from_millis(150));
        send_attach_bytes(data_dir, worker_id, b"\r");
        *approved_offset = clean.len();
        *approved_count += 1;
        *last_approved_at = Instant::now();
        eprintln!(
            "[c1-real] confirmado git commit local seguro no worktree (count={approved_count})"
        );
        return true;
    }
    false
}

#[ignore = "requer harnesses reais codex e claude autenticados; não usar auto-aprovação"]
#[test]
fn real_codex_worker_and_claude_reviewer_full_cycle() {
    require_harness("codex");
    require_harness("claude");

    let guards = harness_config_guards();
    let before_shas: Vec<Option<String>> = guards.iter().map(ConfigGuard::current_sha).collect();

    let mut attempt_notes = Vec::new();
    let mut final_outcome: Option<(usize, String)> = None;

    for attempt in 1..=3 {
        let data = TempDir::new().unwrap();
        let base = TempDir::new().unwrap();
        let aux = TempDir::new().unwrap();
        let data_dir = data.path();

        let (mut cfg, notify_log, token_dir) =
            setup_deterministic_scripts(aux.path(), &["approved"], 3);
        // Usa os harnesses REAIS `claude` (revisor oneshot padrão) e `codex` (worker).
        let default_cfg = OctryxConfig::default();
        cfg.agents
            .insert("claude".to_string(), default_cfg.agents["claude"].clone());
        cfg.agents
            .insert("codex".to_string(), default_cfg.agents["codex"].clone());

        let cwd = linked_worktree_configured(
            base.path(),
            &[
                (
                    "Cargo.toml",
                    "[package]\nname = \"mini-soma\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
                ),
                (
                    "src/lib.rs",
                    "pub fn soma(a: i32, b: i32) -> i32 {\n    a - b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn test_soma() {\n        assert_eq!(soma(2, 3), 5);\n    }\n}\n",
                ),
            ],
            &cfg,
        );

        // Opt-in explícito: este teste real lê pty.raw.log para confirmar o commit do Codex.
        let mut daemon = spawn_daemon_with_env(data_dir, &[("OCTRYX_RAW_PTY_LOG", "1")]);
        let daemon_pid = daemon.pid();

        let (lead_id, lead_token) = spawn_fake_lead(data_dir, &cwd, &token_dir);
        let mut lead_mcp = McpProc::spawn(data_dir, &cwd, &lead_token);

        let (is_err, created) = lead_mcp.tool_call(
            "create_task",
            json!({
                "task": {
                    "id": "t-real-4a",
                    "goal": "Corrigir soma(a, b) em src/lib.rs para retornar a + b",
                    "acceptance": [
                        "Em src/lib.rs, soma(a, b) retorna a + b",
                        "cargo test --offline passa"
                    ],
                    "allowed_paths": ["src/lib.rs"],
                    "checks": ["cargo test --offline"],
                    "limits": { "max_rounds": 3, "max_minutes": 45, "max_total_minutes": 120 }
                }
            }),
        );
        assert!(!is_err, "create_task falhou: {created:?}");

        let prompt = match attempt {
            1 => {
                "Task t-real-4a: edite src/lib.rs para soma(a, b) retornar a + b. Depois rode `cargo test --offline`, faça `git add src/lib.rs && git commit -m 'fix soma'`, e chame a tool MCP `submit`."
            }
            2 => {
                "Edite apenas src/lib.rs mudando `a - b` para `a + b`. Rode `cargo test --offline`, faça `git add src/lib.rs && git commit -m 'fix soma'` e chame a tool MCP `submit` (do servidor octryx)."
            }
            _ => {
                "No worktree atual, troque `a - b` por `a + b` em src/lib.rs, execute `git add src/lib.rs && git commit -m 'fix soma'` e informe via MCP `submit`."
            }
        };

        let (is_err, sp_val) = lead_mcp.tool_call(
            "spawn_agent",
            json!({
                "profile": "codex",
                "task_id": "t-real-4a",
                "prompt": prompt
            }),
        );
        assert!(!is_err, "spawn codex worker falhou: {sp_val:?}");
        let spawned: AgentSpawnResult = serde_json::from_value(sp_val).unwrap();
        let worker_id = spawned.session_id.as_str().to_string();

        let deadline = Instant::now() + Duration::from_secs(120);
        let mut terminal_status = None;
        let mut approved_offset = 0usize;
        let mut approved_count = 0usize;
        let mut last_approved_at = Instant::now() - Duration::from_secs(5);
        while Instant::now() < deadline {
            let state = task_state_json(data_dir, &cwd, "t-real-4a");
            let status = state["status"].as_str().unwrap_or_default().to_string();
            if matches!(status.as_str(), "APPROVED" | "ESCALATED" | "BLOCKED") {
                terminal_status = Some(status);
                break;
            }
            let _ = maybe_confirm_codex_local_git_commit(
                data_dir,
                &worker_id,
                &mut approved_offset,
                &mut approved_count,
                &mut last_approved_at,
            );
            std::thread::sleep(Duration::from_millis(500));
        }

        let home_dir = std::env::var("HOME").unwrap_or_default();
        let pty_path = data_dir
            .join("sessions")
            .join(&worker_id)
            .join("pty.raw.log");
        let pty_tail = fs::read(&pty_path)
            .map(|b| {
                let s = strip_ansi(&b);
                let red = if home_dir.is_empty() {
                    s
                } else {
                    s.replace(&home_dir, "/Users/example")
                };
                let start = red.len().saturating_sub(2000);
                red[start..].to_string()
            })
            .unwrap_or_default();

        let events = all_events(data_dir, &cwd);
        let types: Vec<String> = events
            .iter()
            .filter_map(|e| e["type"].as_str().map(str::to_string))
            .collect();
        let notify_content = fs::read_to_string(&notify_log).unwrap_or_default();

        eprintln!(
            "[tentativa {attempt}] terminal={terminal_status:?} eventos={types:?} notify={notify_content:?}\npty_tail={pty_tail}"
        );
        attempt_notes.push(format!(
            "tentativa {attempt}: terminal={terminal_status:?}, events={types:?}, notify={notify_content:?}"
        ));

        lead_mcp.close();
        let _ = run_octryx(data_dir, &cwd, &["kill", &worker_id]);
        let _ = run_octryx(data_dir, &cwd, &["kill", &lead_id]);
        let status = daemon.terminate_gracefully(Duration::from_secs(5));
        assert!(status.success(), "daemon não encerrou limpo");
        assert!(
            !process_group_exists(daemon_pid),
            "órfãos do grupo {daemon_pid}"
        );

        if let Some(st) = terminal_status {
            final_outcome = Some((attempt, st));
            break;
        }
    }

    for (guard, before) in guards.iter().zip(before_shas.iter()) {
        guard.restore_and_assert();
        assert_eq!(
            &guard.current_sha(),
            before,
            "shasum da config '{}' não voltou ao original",
            guard.path.display()
        );
    }

    assert!(
        final_outcome.is_some(),
        "ciclo real não atingiu APPROVED/ESCALATED em até 3 tentativas:\n{}",
        attempt_notes.join("\n---\n")
    );
    let (attempt_ok, status_ok) = final_outcome.unwrap();
    eprintln!(
        "real_codex_worker_and_claude_reviewer_full_cycle OK na tentativa {attempt_ok} (status={status_ok})"
    );
}

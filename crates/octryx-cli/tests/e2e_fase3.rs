//! Ponta a ponta da Fase 3 (TASK-C1):
//! - Determinísticos: `octryx mcp` contra daemon real (permissões por papel e guardrail de loop).
//! - Real (`#[ignore]`): Claude Code lead despacha worker (`agy`), worker faz `ask`, lead é
//!   acordado por injeção, responde com `reply` e worker recebe a resposta; shasum antes/depois.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::kill as signal_process;
use nix::unistd::Pid;
use octryx_core::api::{AttachFrame, METHOD_SESSION_ATTACH};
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

fn harness_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_harness.py")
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

fn spawn_fake_session(
    data_dir: &Path,
    cwd: &Path,
    profile: &str,
    role: &str,
    token_out: &Path,
) -> (String, String) {
    let out = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(["spawn", profile, "--role", role, "--workdir"])
        .arg(cwd)
        .env("TOKEN_OUT", token_out)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "spawn {profile}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let session_id = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(1)
        .expect("id da sessão")
        .to_string();

    let deadline = Instant::now() + Duration::from_secs(3);
    let token = loop {
        if let Ok(tok) = fs::read_to_string(token_out) {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                break trimmed.to_string();
            }
        }
        assert!(
            Instant::now() < deadline,
            "token não gravado em {}",
            token_out.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    (session_id, token)
}

struct McpProc {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpProc {
    fn spawn(data_dir: &Path, token: &str) -> Self {
        let mut child = Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(data_dir)
            .arg("mcp")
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
                "clientInfo": { "name": "c1-test", "version": "0.1" }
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

fn setup_fake_harness_toml(cwd: &Path, extra_toml: &str) {
    let wrap = cwd.join("wrap.py");
    fs::write(
        &wrap,
        format!(
            r#"#!/usr/bin/env python3
import os, sys
out = os.environ.get("TOKEN_OUT")
if out:
    with open(out, "w") as f:
        f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
os.execv(sys.executable, [sys.executable, "-u", r"{}"])
"#,
            harness_path().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrap, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        cwd.join("octryx.toml"),
        format!(
            "{extra_toml}\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TOKEN_OUT\"]\n",
            wrap.display()
        ),
    )
    .unwrap();
}

#[test]
fn worker_cannot_list_or_call_lead_tools_via_octryx_mcp() {
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data_dir = data.path();
    let cwd = work.path();
    setup_fake_harness_toml(cwd, "");

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let (lead_id, lead_tok) =
        spawn_fake_session(data_dir, cwd, "fake", "lead", &cwd.join("lead.tok"));
    let (worker_id, worker_tok) =
        spawn_fake_session(data_dir, cwd, "fake", "worker", &cwd.join("worker.tok"));

    let mut lead_mcp = McpProc::spawn(data_dir, &lead_tok);
    let mut worker_mcp = McpProc::spawn(data_dir, &worker_tok);

    let lead_tools = lead_mcp.tools_list();
    assert!(lead_tools.iter().any(|t| t == "spawn_agent"));
    assert!(lead_tools.iter().any(|t| t == "create_task"));
    assert!(lead_tools.iter().any(|t| t == "ask"));

    let worker_tools = worker_mcp.tools_list();
    assert!(!worker_tools.iter().any(|t| t == "spawn_agent"));
    assert!(!worker_tools.iter().any(|t| t == "create_task"));
    assert!(worker_tools.iter().any(|t| t == "ask"));
    assert!(worker_tools.iter().any(|t| t == "wait_for_events"));

    // Worker forçando chamadas de tools exclusivas de lead recebe isError + ERR_FORBIDDEN.
    let (is_err_spawn, body_spawn) = worker_mcp.tool_call(
        "spawn_agent",
        json!({ "profile": "fake", "prompt": "nao deveria rodar" }),
    );
    assert!(is_err_spawn);
    assert_eq!(body_spawn["error"], "ERR_FORBIDDEN");

    let (is_err_task, body_task) = worker_mcp.tool_call(
        "create_task",
        json!({
            "task": {
                "id": "T-FORBIDDEN",
                "goal": "proibido",
                "acceptance": ["ok"],
                "allowed_paths": ["src/**"]
            }
        }),
    );
    assert!(is_err_task);
    assert_eq!(body_task["error"], "ERR_FORBIDDEN");

    lead_mcp.close();
    worker_mcp.close();

    assert!(
        run_octryx(data_dir, cwd, &["kill", &lead_id])
            .status
            .success()
    );
    assert!(
        run_octryx(data_dir, cwd, &["kill", &worker_id])
            .status
            .success()
    );
    let status = daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(status.success());
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos do grupo {daemon_pid}"
    );
}

#[test]
fn message_loop_between_two_sessions_is_stopped_by_guardrail() {
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data_dir = data.path();
    let cwd = work.path();
    setup_fake_harness_toml(
        cwd,
        "[guardrails]\nmax_causal_depth = 3\nmax_messages_per_minute = 20\n",
    );

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let (id_a, tok_a) = spawn_fake_session(data_dir, cwd, "fake", "lead", &cwd.join("a.tok"));
    let (id_b, tok_b) = spawn_fake_session(data_dir, cwd, "fake", "worker", &cwd.join("b.tok"));

    let mut mcp_a = McpProc::spawn(data_dir, &tok_a);
    let mut mcp_b = McpProc::spawn(data_dir, &tok_b);

    // depth 0: A -> ask B
    let (err, res0) = mcp_a.tool_call("ask", json!({ "to": id_b, "question": "ping 0" }));
    assert!(!err, "ask depth 0 falhou: {res0:?}");
    let mut current_msg_id = res0["message_id"].as_str().unwrap().to_string();

    // depth 1, 2, 3: B -> A -> B -> A
    for step in 1..=3 {
        let caller = if step % 2 == 1 {
            &mut mcp_b
        } else {
            &mut mcp_a
        };
        let (is_err, res) = caller.tool_call(
            "reply",
            json!({ "message_id": current_msg_id, "body": format!("pong {step}") }),
        );
        assert!(!is_err, "reply depth {step} falhou: {res:?}");
        current_msg_id = res["message_id"].as_str().unwrap().to_string();
    }

    // depth 4 (> max_causal_depth=3): A tenta responder de novo -> ERR_GUARDRAIL.
    let (is_err_loop, body_loop) = mcp_a.tool_call(
        "reply",
        json!({ "message_id": current_msg_id, "body": "loop infinito" }),
    );
    assert!(
        is_err_loop,
        "depth 4 deveria disparar guardrail: {body_loop:?}"
    );
    assert_eq!(body_loop["error"], "ERR_GUARDRAIL");

    // Verifica evento agents.<id>.guardrail publicado no bus.
    let ev_out = run_octryx(
        data_dir,
        cwd,
        &[
            "events",
            "list",
            "--filter",
            &format!("agents.{id_a}.guardrail"),
            "--json",
        ],
    );
    assert!(ev_out.status.success());
    let events: Vec<Value> = serde_json::from_slice(&ev_out.stdout).unwrap();
    assert_eq!(events.len(), 1);
    assert!(
        events[0]["payload"]["reason"]
            .as_str()
            .unwrap()
            .contains("max_causal_depth")
    );

    mcp_a.close();
    mcp_b.close();

    assert!(run_octryx(data_dir, cwd, &["kill", &id_a]).status.success());
    assert!(run_octryx(data_dir, cwd, &["kill", &id_b]).status.success());
    let status = daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(status.success());
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos do grupo {daemon_pid}"
    );
}

// ---------------------------------------------------------------------------
// Teste real da Fase 3 (#[ignore], permissões normais, sem auto-aprovação)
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

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "Octryx")
        .env("GIT_AUTHOR_EMAIL", "octryx@localhost")
        .env("GIT_COMMITTER_NAME", "Octryx")
        .env("GIT_COMMITTER_EMAIL", "octryx@localhost")
        .output()
        .expect("git");
    assert!(
        out.status.success(),
        "git {args:?} falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn linked_worktree(base: &Path) -> PathBuf {
    let repo = base.join("main-repo");
    fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "--quiet", "-b", "main"]);
    fs::write(repo.join("README.md"), "fase3 e2e\n").unwrap();
    run_git(&repo, &["add", "README.md"]);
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
    serde_json::from_slice(&out.stdout).unwrap_or_default()
}

fn wait_for_agent_state(
    data_dir: &Path,
    cwd: &Path,
    session_id: &str,
    want: &str,
    timeout: Duration,
) {
    let prefix = format!("agents.{session_id}.");
    let deadline = Instant::now() + timeout;
    loop {
        let evs = all_events(data_dir, cwd);
        let hit = evs.iter().any(|e| {
            e["type"] == "state_changed"
                && e["subject"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(&prefix))
                && e["payload"]["change"]["state"]["state"] == want
        });
        if hit {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "sessão {session_id} não chegou a {want}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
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

fn inject_via_attach(data_dir: &Path, session_id: &str, prompt: &str) {
    let mut paste = Vec::new();
    paste.extend_from_slice(b"\x1b[200~");
    paste.extend_from_slice(prompt.as_bytes());
    paste.extend_from_slice(b"\x1b[201~");
    send_attach_bytes(data_dir, session_id, &paste);
    std::thread::sleep(Duration::from_millis(120));
    send_attach_bytes(data_dir, session_id, b"\r");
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

/// Simula a confirmação humana no terminal (`octryx attach`) quando o worker `agy`
/// solicita permissão interativa exclusivamente para chamar uma tool MCP `octryx_octryx/*`.
fn maybe_approve_agy_octryx_mcp(
    data_dir: &Path,
    worker_id: &str,
    approved_offset: &mut usize,
    approved_count: &mut usize,
    last_approved_at: &mut Instant,
) -> bool {
    if last_approved_at.elapsed() < Duration::from_secs(2) {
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
    let Some(rel_idx) = tail.rfind("Allow calling this tool?") else {
        return false;
    };
    let after = &tail[rel_idx..];
    if !after.contains("Yes, allow tool call") {
        return false;
    }
    let ctx_start = tail[..rel_idx]
        .char_indices()
        .rev()
        .nth(250)
        .map_or(0, |(i, _)| i);
    let context = &tail[ctx_start..rel_idx];
    if context.contains("octryx_octryx/") {
        std::thread::sleep(Duration::from_millis(200));
        send_attach_bytes(data_dir, worker_id, b"\r");
        *approved_offset = clean.len();
        *approved_count += 1;
        *last_approved_at = Instant::now();
        return true;
    }
    false
}

fn require_harness(bin: &str) {
    let ok = Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(ok, "harness '{bin}' ausente no PATH");
}

#[ignore = "requer harnesses reais claude e agy autenticados; não usar auto-aprovação"]
#[test]
fn real_claude_lead_dispatches_agy_worker_ask_reply_flow() {
    require_harness("claude");
    require_harness("agy");

    let guards = harness_config_guards();
    let before_shas: Vec<Option<String>> = guards.iter().map(ConfigGuard::current_sha).collect();

    let mut attempt_notes = Vec::new();
    let mut succeeded = false;

    for attempt in 1..=3 {
        let data = TempDir::new().unwrap();
        let base = TempDir::new().unwrap();
        let data_dir = data.path();
        let cwd = linked_worktree(base.path());
        octryx_init(&cwd);

        // Opt-in explícito: este teste real lê pty.raw.log para observar o modal MCP.
        let mut daemon = spawn_daemon_with_env(data_dir, &[("OCTRYX_RAW_PTY_LOG", "1")]);
        let daemon_pid = daemon.pid();

        // Sobe Claude Code como lead com permissões normais (liberando apenas as tools MCP de
        // comunicação do Octryx para não travar no diálogo de permissão de tool MCP desconhecida).
        let spawn_out = Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(data_dir)
            .current_dir(&cwd)
            .args([
                "spawn",
                "claude",
                "--role",
                "lead",
                "--managed-worktree",
                "--workdir",
            ])
            .arg(&cwd)
            .args([
                "--",
                "--allowedTools",
                "mcp__octryx__create_task,mcp__octryx__spawn_agent,mcp__octryx__read_inbox,mcp__octryx__ack,mcp__octryx__reply,mcp__octryx__send,mcp__octryx__ask,mcp__octryx__wait_for_events,mcp__octryx__status",
            ])
            .env("TERM", "xterm-256color")
            .env("LANG", "en_US.UTF-8")
            .output()
            .unwrap();
        assert!(
            spawn_out.status.success(),
            "spawn claude lead falhou: {}",
            String::from_utf8_lossy(&spawn_out.stderr)
        );
        let lead_id = String::from_utf8_lossy(&spawn_out.stdout)
            .split_whitespace()
            .nth(1)
            .expect("lead id")
            .to_string();

        wait_for_agent_state(data_dir, &cwd, &lead_id, "idle", Duration::from_secs(90));

        // Injeta instrução explícita e mínima no terminal do lead para usar create_task + spawn_agent
        // subindo um worker agy que pergunta via ask e espera via wait_for_events.
        // Pede ao lead que encerre o turno logo após spawn_agent (sem chamar wait_for_events) para
        // exercitar a entrega reativa por injeção no terminal quando a pergunta do worker chegar.
        let lead_prompt = "Use the octryx MCP tools create_task and spawn_agent now (do not edit files or run shell commands): \
1) create_task with id T-E2E-1, goal 'Ask lead for the magic token', acceptance ['receive reply'], allowed_paths ['README.md']; \
2) spawn_agent with profile 'agy', task_id 'T-E2E-1', and prompt: 'Call octryx MCP tool ask with to=\"lead\" and question=\"MAGIC_WORD?\". Then call wait_for_events with the returned message_id as correlation_id and timeout_ms=60000. Once you get the reply, do nothing else.' \
After spawn_agent returns, immediately reply with a 1-line confirmation and finish your turn (do NOT call wait_for_events). \
Later, when a new incoming message prompt is injected into this session, call read_inbox, call reply with body 'OCTRYX_OK_42', and call ack.";
        inject_via_attach(data_dir, &lead_id, lead_prompt);

        let deadline = Instant::now() + Duration::from_secs(110);
        let mut flow_ok = false;
        let mut last_summary = String::new();
        let mut approved_offset = 0usize;
        let mut approved_mcp_prompts = 0usize;
        let mut last_approved_at = Instant::now() - Duration::from_secs(10);

        while Instant::now() < deadline {
            let evs = all_events(data_dir, &cwd);

            let has_task = evs.iter().any(|e| e["subject"] == "tasks.T-E2E-1.created");
            let worker_id = evs.iter().find_map(|e| {
                let subj = e["subject"].as_str()?;
                if e["type"] == "spawned" && !subj.contains(&lead_id) {
                    Some(e["payload"]["session"]["session_id"].as_str()?.to_string())
                } else {
                    None
                }
            });
            if let Some(ref wid) = worker_id {
                let _ = maybe_approve_agy_octryx_mcp(
                    data_dir,
                    wid,
                    &mut approved_offset,
                    &mut approved_mcp_prompts,
                    &mut last_approved_at,
                );
            }
            let has_ask_to_lead = evs.iter().any(|e| {
                e["subject"].as_str() == Some(&format!("msgs.{lead_id}"))
                    && e["payload"]["expects_reply"] == true
            });
            let has_inject_lead = evs.iter().any(|e| {
                e["subject"].as_str() == Some(&format!("agents.{lead_id}.message_delivered"))
                    && e["payload"]["channel"] == "inject"
            });
            let has_reply_to_worker = worker_id.as_ref().is_some_and(|wid| {
                evs.iter().any(|e| {
                    e["subject"].as_str() == Some(&format!("msgs.{wid}"))
                        && e["correlation_id"].is_string()
                })
            });
            let worker_received = worker_id.as_ref().is_some_and(|wid| {
                evs.iter().any(|e| {
                    e["subject"].as_str() == Some(&format!("agents.{wid}.message_delivered"))
                        && matches!(
                            e["payload"]["channel"].as_str(),
                            Some("wait" | "read" | "inject")
                        )
                })
            });

            last_summary = format!(
                "task={has_task} worker={worker_id:?} mcp_approvals={approved_mcp_prompts} ask={has_ask_to_lead} inject_lead={has_inject_lead} reply={has_reply_to_worker} worker_rx={worker_received}"
            );

            if has_task
                && worker_id.is_some()
                && has_ask_to_lead
                && has_inject_lead
                && has_reply_to_worker
                && worker_received
            {
                // Confirma worktree gerenciado no disco.
                let wt_dir = worker_id
                    .as_ref()
                    .map(|wid| data_dir.join("worktrees").join(wid));
                assert!(
                    wt_dir.as_ref().is_some_and(|p| p.is_dir()),
                    "worktree gerenciado ausente"
                );
                flow_ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }

        let evs = all_events(data_dir, &cwd);
        eprintln!(
            "=== tentativa {attempt}: {last_summary} (eventos={}) ===",
            evs.len()
        );
        if !flow_ok {
            let worker_id = evs.iter().find_map(|e| {
                let subj = e["subject"].as_str()?;
                if e["type"] == "spawned" && !subj.contains(&lead_id) {
                    Some(e["payload"]["session"]["session_id"].as_str()?.to_string())
                } else {
                    None
                }
            });
            let home_dir = std::env::var("HOME").unwrap_or_default();
            if let Some(ref wid) = worker_id {
                let pty_path = data_dir.join("sessions").join(wid).join("pty.raw.log");
                if let Ok(raw) = fs::read(&pty_path) {
                    let clean = strip_ansi(&raw);
                    let tail: Vec<&str> = clean
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty() && !l.contains('@'))
                        .collect();
                    let start = tail.len().saturating_sub(15);
                    eprintln!("=== worker pty tail ===");
                    for line in &tail[start..] {
                        let red = if home_dir.is_empty() {
                            (*line).to_string()
                        } else {
                            line.replace(&home_dir, "/Users/example")
                        };
                        eprintln!("  | {red}");
                    }
                }
            }
        }

        // Encerra todas as sessões vivas e o daemon antes de checar shasum/órfãos.
        let sessions_out = run_octryx(data_dir, &cwd, &["sessions", "--json"]);
        if sessions_out.status.success()
            && let Ok(list) = serde_json::from_slice::<Vec<Value>>(&sessions_out.stdout)
        {
            for sess in list {
                if let Some(sid) = sess["session_id"].as_str() {
                    let _ = run_octryx(data_dir, &cwd, &["kill", sid]);
                }
            }
        }
        let _ = daemon.terminate_gracefully(Duration::from_secs(5));
        assert!(
            !process_group_exists(daemon_pid),
            "órfãos do grupo {daemon_pid}"
        );

        attempt_notes.push(format!("attempt {attempt}: {last_summary}"));
        if flow_ok {
            succeeded = true;
            break;
        }
    }

    // Restaura e confere shasum das configs globais (nota: se o Claude gravou campos extras além
    // de hasTrustDialogAccepted, o ConfigGuard garante shasum idêntico antes/depois).
    for (guard, before) in guards.iter().zip(before_shas.iter()) {
        guard.restore_and_assert();
        assert_eq!(&guard.current_sha(), before);
    }

    assert!(
        succeeded,
        "fluxo ponta a ponta real falhou após 3 tentativas: {}",
        attempt_notes.join(" | ")
    );
}

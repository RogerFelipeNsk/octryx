//! TASK-B1: retomada nativa e sandbox `writable_roots` do Codex.
//!
//! Os testes `#[ignore]` falam com harnesses reais (permissões normais, sem
//! auto-aprovação). Capturas vão para `/tmp` e não entram no git.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use octryx_adapters::{Adapter, CodexAdapter, SessionSpec};
use octryx_core::{SessionId, SessionRole};
use serde_json::Value;

const TOKEN: &str = "octryx-resume-probe";
const FIRST: &str = "Reply with exactly the token octryx-resume-probe and nothing else. Do not use tools. Do not run commands.";
const SECOND: &str = "What token did I ask you to reply with in the previous turn? Reply with that token only. Do not use tools. Do not run commands.";

struct ConfigGuard {
    path: PathBuf,
    original: Option<Vec<u8>>,
    existed: bool,
    before: Option<String>,
}

impl ConfigGuard {
    fn snapshot(path: PathBuf) -> Self {
        let (existed, original, before) = match fs::read(&path) {
            Ok(bytes) => {
                let sum = shasum_hex(&bytes);
                (true, Some(bytes), Some(sum))
            }
            Err(_) => (false, None, None),
        };
        Self {
            path,
            original,
            existed,
            before,
        }
    }

    fn restore(&self) {
        if self.existed {
            if let Some(bytes) = &self.original {
                let _ = fs::write(&self.path, bytes);
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn assert_restored(&self) {
        self.restore();
        match (self.existed, fs::read(&self.path)) {
            (true, Ok(now)) => {
                let after = shasum_hex(&now);
                assert_eq!(
                    self.before.as_deref(),
                    Some(after.as_str()),
                    "config global {} mudou",
                    self.path.display()
                );
            }
            (false, Ok(_)) => panic!("teste criou {}", self.path.display()),
            (true, Err(_)) => panic!("config {} sumiu", self.path.display()),
            (false, Err(_)) => {}
        }
    }
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn shasum_hex(bytes: &[u8]) -> String {
    Command::new("shasum")
        .args(["-a", "256"])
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

fn home_join(rel: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(rel)
}

fn which(bin: &str) -> bool {
    Command::new("which")
        .arg(bin)
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn wait_child(mut child: std::process::Child, timeout: Duration, label: &str) -> Output {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            if let Some(mut pipe) = child.stdout.take() {
                let _ = pipe.read_to_end(&mut stdout);
            }
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_end(&mut stderr);
            }
            return Output {
                status,
                stdout,
                stderr,
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{label} excedeu {}s", timeout.as_secs());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn run_cmd(program: &str, args: &[String], cwd: &Path, timeout: Duration, label: &str) -> Output {
    let child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|err| panic!("{program} spawn: {err}"));
    wait_child(child, timeout, label)
}

fn git_init(dir: &Path) {
    let status = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    assert!(status.success(), "git init falhou");
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} falhou");
}

fn probe_uuid() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let pid = u128::from(std::process::id());
    let n = nanos ^ (pid << 72);
    format!(
        "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
        (n >> 96) as u32,
        (n >> 80) as u16,
        (n >> 64) as u16 & 0x0fff,
        (n >> 48) as u16 & 0x0fff,
        n as u64 & 0xffff_ffff_ffff
    )
}

fn capture(name: &str, stdout: &str) {
    let _ = fs::write(std::env::temp_dir().join(name), stdout.as_bytes());
}

fn jsonl_thread_id(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(id) = value
            .get("thread_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return Some(id.to_string());
        }
    }
    None
}

fn json_string_field(stdout: &str, keys: &[&str]) -> Option<String> {
    let value: Value = serde_json::from_str(stdout).ok()?;
    for key in keys {
        if let Some(id) = value
            .get(*key)
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        {
            return Some(id.to_string());
        }
    }
    None
}

fn writable_roots_from_plan(args: &[String]) -> Option<String> {
    args.windows(2)
        .find(|pair| {
            pair[0] == "-c" && pair[1].starts_with("sandbox_workspace_write.writable_roots=")
        })
        .map(|pair| pair[1].clone())
}

#[test]
fn resume_args_append_after_prepare() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = SessionSpec::new(
        SessionId::new("sess-resume").unwrap(),
        SessionRole::Lead,
        tmp.path(),
        tmp.path().join("session"),
        PathBuf::from("/opt/octryx"),
        "OCTRYX_SESSION_TOKEN",
    );
    let adapter = CodexAdapter::new();
    let mut plan = adapter.prepare(&spec).unwrap();
    let extra = adapter.resume_args("thread-native").unwrap();
    plan.args.extend(extra);
    assert_eq!(
        &plan.args[plan.args.len() - 2..],
        ["resume", "thread-native"]
    );
}

#[ignore = "requer harness claude autenticado; não usar auto-aprovação"]
#[test]
fn real_claude_native_resume_recalls_prior_token() {
    assert!(which("claude"), "claude precisa estar no PATH");
    let guard = ConfigGuard::snapshot(home_join(".claude.json"));
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    git_init(&workdir);
    let id = probe_uuid();
    // A mesma linha de comando do daemon: `prepare()` na sessão nova e `prepare()` com
    // `resume_args` na retomada.
    let adapter = octryx_adapters::ClaudeAdapter::new();
    let mut spec = SessionSpec::new(
        SessionId::new("sess-resume").unwrap(),
        SessionRole::Lead,
        &workdir,
        tmp.path().join("session"),
        // Hooks e MCP não fazem parte deste teste.
        PathBuf::from("/usr/bin/true"),
        "OCTRYX_SESSION_TOKEN",
    );
    spec.native_session_id = Some(id.clone());
    let command_line = |spec: &SessionSpec, prompt: &str| {
        let plan = adapter.prepare(spec).unwrap();
        octryx_adapters::materialize(&plan, spec).unwrap();
        let mut args = plan.args;
        args.extend(["-p", prompt, "--output-format", "json"].map(String::from));
        args
    };
    let first = run_cmd(
        "claude",
        &command_line(&spec, FIRST),
        &workdir,
        Duration::from_secs(120),
        "claude first",
    );
    let stdout1 = String::from_utf8_lossy(&first.stdout);
    capture("octryx-b1-claude-resume-1.json", &stdout1);
    assert!(
        first.status.success(),
        "claude first falhou status={:?} stderr_len={}",
        first.status.code(),
        first.stderr.len()
    );
    assert!(
        stdout1.contains(TOKEN),
        "primeira resposta sem token (len={})",
        stdout1.len()
    );
    spec.extra_args = adapter.resume_args(&id).unwrap();
    let args = command_line(&spec, SECOND);
    let second = run_cmd(
        "claude",
        &args,
        &workdir,
        Duration::from_secs(120),
        "claude resume",
    );
    let stdout2 = String::from_utf8_lossy(&second.stdout);
    capture("octryx-b1-claude-resume-2.json", &stdout2);
    assert!(
        second.status.success(),
        "claude resume falhou status={:?} stderr_len={}",
        second.status.code(),
        second.stderr.len()
    );
    assert!(
        stdout2.contains(TOKEN),
        "retomada sem o token anterior (len={})",
        stdout2.len()
    );
    guard.assert_restored();
}

#[ignore = "requer harness codex autenticado; não usar auto-aprovação"]
#[test]
fn real_codex_native_resume_recalls_prior_token() {
    assert!(which("codex"), "codex precisa estar no PATH");
    let guard = ConfigGuard::snapshot(home_join(".codex/config.toml"));
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    git_init(&workdir);
    let first = run_cmd(
        "codex",
        &[
            "exec".into(),
            "--json".into(),
            "--skip-git-repo-check".into(),
            "--ignore-user-config".into(),
            FIRST.into(),
        ],
        &workdir,
        Duration::from_secs(120),
        "codex first",
    );
    let stdout1 = String::from_utf8_lossy(&first.stdout);
    capture("octryx-b1-codex-resume-1.jsonl", &stdout1);
    assert!(
        first.status.success(),
        "codex first falhou status={:?} stderr_len={}",
        first.status.code(),
        first.stderr.len()
    );
    assert!(
        stdout1.contains(TOKEN),
        "primeira resposta sem token (len={})",
        stdout1.len()
    );
    let id = jsonl_thread_id(&stdout1).expect("thread_id no JSONL do Codex");
    let extra = CodexAdapter::new().resume_args(&id).unwrap();
    let mut args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--skip-git-repo-check".to_string(),
        "--ignore-user-config".to_string(),
    ];
    args.extend(extra);
    args.push(SECOND.to_string());
    let second = run_cmd(
        "codex",
        &args,
        &workdir,
        Duration::from_secs(120),
        "codex resume",
    );
    let stdout2 = String::from_utf8_lossy(&second.stdout);
    capture("octryx-b1-codex-resume-2.jsonl", &stdout2);
    assert!(
        second.status.success(),
        "codex resume falhou status={:?} stderr_len={}",
        second.status.code(),
        second.stderr.len()
    );
    assert!(
        stdout2.contains(TOKEN),
        "retomada sem o token anterior (len={})",
        stdout2.len()
    );
    guard.assert_restored();
}

#[ignore = "requer harness agy autenticado; não usar auto-aprovação"]
#[test]
fn real_agy_native_resume_recalls_prior_token() {
    assert!(which("agy"), "agy precisa estar no PATH");
    let guard = ConfigGuard::snapshot(home_join(".gemini/antigravity-cli/settings.json"));
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    git_init(&workdir);
    let first = run_cmd(
        "agy",
        &[
            "-p".into(),
            FIRST.into(),
            "--output-format".into(),
            "json".into(),
            "--mode".into(),
            "plan".into(),
        ],
        &workdir,
        Duration::from_secs(120),
        "agy first",
    );
    let stdout1 = String::from_utf8_lossy(&first.stdout);
    capture("octryx-b1-agy-resume-1.json", &stdout1);
    assert!(
        first.status.success(),
        "agy first falhou status={:?} stderr_len={}",
        first.status.code(),
        first.stderr.len()
    );
    assert!(
        stdout1.contains(TOKEN),
        "primeira resposta sem token (len={})",
        stdout1.len()
    );
    let id = json_string_field(&stdout1, &["conversation_id", "conversationId"])
        .expect("conversation_id no JSON do agy");
    let extra = octryx_adapters::AntigravityAdapter::new()
        .resume_args(&id)
        .unwrap();
    let mut args = vec![
        "-p".to_string(),
        SECOND.to_string(),
        "--output-format".to_string(),
        "json".to_string(),
        "--mode".to_string(),
        "plan".to_string(),
    ];
    args.extend(extra);
    let second = run_cmd(
        "agy",
        &args,
        &workdir,
        Duration::from_secs(120),
        "agy resume",
    );
    let stdout2 = String::from_utf8_lossy(&second.stdout);
    capture("octryx-b1-agy-resume-2.json", &stdout2);
    assert!(
        second.status.success(),
        "agy resume falhou status={:?} stderr_len={}",
        second.status.code(),
        second.stderr.len()
    );
    assert!(
        stdout2.contains(TOKEN),
        "retomada sem o token anterior (len={})",
        stdout2.len()
    );
    guard.assert_restored();
}

#[ignore = "requer harness codex autenticado; não usar auto-aprovação"]
#[test]
fn real_codex_managed_worktree_commits_without_sandbox_prompt() {
    assert!(which("codex"), "codex precisa estar no PATH");
    let guard = ConfigGuard::snapshot(home_join(".codex/config.toml"));
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    git(
        &repo,
        &[
            "-c",
            "user.email=octryx@example.com",
            "-c",
            "user.name=octryx",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "init",
        ],
    );
    let wt = tmp.path().join("wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            wt.to_str().unwrap(),
            "-b",
            "octryx-wt",
        ],
    );
    git(&wt, &["config", "user.email", "octryx@example.com"]);
    git(&wt, &["config", "user.name", "octryx"]);
    let mut spec = SessionSpec::new(
        SessionId::new("sess-sandbox").unwrap(),
        SessionRole::Worker,
        &wt,
        tmp.path().join("session"),
        PathBuf::from("/opt/octryx"),
        "OCTRYX_SESSION_TOKEN",
    );
    spec.managed_worktree = true;
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    let roots = writable_roots_from_plan(&plan.args).expect("writable_roots no plano");
    let common = fs::canonicalize(repo.join(".git")).unwrap();
    assert!(
        roots.contains(&common.display().to_string())
            || roots.contains(&repo.join(".git").display().to_string()),
        "{roots}"
    );
    let args = vec![
        "exec".to_string(),
        "--json".to_string(),
        "--ephemeral".to_string(),
        "--skip-git-repo-check".to_string(),
        "--ignore-user-config".to_string(),
        "-s".to_string(),
        "workspace-write".to_string(),
        "-c".to_string(),
        "approval_policy=\"never\"".to_string(),
        "-c".to_string(),
        roots,
        "Create a file named note.txt containing exactly the word ok. Then run git add note.txt and git commit -m octryx-sandbox-probe. Do not ask for confirmation. Do not use MCP. Reply DONE after the commit exists.".to_string(),
    ];
    let out = run_cmd(
        "codex",
        &args,
        &wt,
        Duration::from_secs(180),
        "codex sandbox commit",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    capture("octryx-b1-codex-sandbox-commit.jsonl", &stdout);
    assert!(
        out.status.success(),
        "codex exec falhou status={:?} stderr={} stdout_len={}",
        out.status.code(),
        stderr.chars().take(240).collect::<String>(),
        stdout.len()
    );
    let log = Command::new("git")
        .args(["log", "-1", "--pretty=%s"])
        .current_dir(&wt)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    let subject = String::from_utf8_lossy(&log.stdout);
    assert!(
        subject.contains("octryx-sandbox-probe"),
        "commit ausente: {subject:?} stdout_len={}",
        stdout.len()
    );
    assert!(
        !stdout
            .to_ascii_lowercase()
            .contains("would you like to run"),
        "diálogo de confirmação no JSONL"
    );
    guard.assert_restored();
}

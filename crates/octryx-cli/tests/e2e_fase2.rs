//! Ponta a ponta da Fase 2C (TASK-C1): daemon real + três sessões `pty-generic`
//! com o harness falso, e testes `#[ignore]` com Claude Code, Codex e `agy`
//! reais (permissões normais, sem auto-aprovação; prompts mínimos).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::kill as signal_process;
use nix::unistd::Pid;
use octryx_pty::{PtySession, SpawnSpec};
use serde_json::Value;
use tempfile::TempDir;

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
    let log = fs::File::create(data_dir.join("octryxd.log")).unwrap();
    let child = Command::new(octryxd_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("octryxd");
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

fn events_list(data_dir: &Path, cwd: &Path) -> Vec<Value> {
    let out = run_octryx(
        data_dir,
        cwd,
        &[
            "events", "list", "--filter", "agents.>", "--json", "--limit", "200",
        ],
    );
    assert!(
        out.status.success(),
        "events list: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| Vec::new())
}

fn state_changes_for(events: &[Value], session_id: &str) -> Vec<String> {
    let prefix = format!("agents.{session_id}.");
    events
        .iter()
        .filter(|e| {
            e["type"] == "state_changed"
                && e["subject"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(&prefix))
        })
        .filter_map(|e| {
            e["payload"]["change"]["state"]["state"]
                .as_str()
                .map(str::to_string)
        })
        .collect()
}

fn wait_state(data_dir: &Path, cwd: &Path, session_id: &str, want: &str, timeout: Duration) {
    wait_state_count(data_dir, cwd, session_id, want, 1, timeout);
}

fn wait_state_count(
    data_dir: &Path,
    cwd: &Path,
    session_id: &str,
    want: &str,
    min: usize,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        let evs = events_list(data_dir, cwd);
        let n = state_changes_for(&evs, session_id)
            .iter()
            .filter(|s| *s == want)
            .count();
        if n >= min {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "sessão {session_id} não chegou a {want} (x{min}); estados={:?} eventos={evs:?}",
            state_changes_for(&evs, session_id)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn spawn_profile(data_dir: &Path, cwd: &Path, profile: &str, token_out: &Path) -> String {
    let out = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(["spawn", profile, "--role", "worker", "--workdir"])
        .arg(cwd)
        .env("TOKEN_OUT", token_out)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "spawn {profile}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout
        .split_whitespace()
        .nth(1)
        .expect("id da sessão")
        .to_string()
}

#[test]
fn e2e_fase2_three_fake_sessions_attach_hook_kill_no_orphans() {
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data_dir = data.path();
    let cwd = work.path();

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

    let toml = format!(
        r#"
[agents.alpha]
command = "{wrap}"
adapter = "pty-generic"
env_allow = ["PATH", "HOME", "TOKEN_OUT"]

[agents.beta]
command = "{wrap}"
adapter = "pty-generic"
env_allow = ["PATH", "HOME", "TOKEN_OUT"]

[agents.gamma]
command = "{wrap}"
adapter = "pty-generic"
env_allow = ["PATH", "HOME", "TOKEN_OUT"]
"#,
        wrap = wrap.display()
    );
    fs::write(cwd.join("octryx.toml"), toml).unwrap();

    let mut daemon = spawn_daemon(data_dir);
    let daemon_pid = daemon.pid();

    let t1 = cwd.join("token-alpha.txt");
    let t2 = cwd.join("token-beta.txt");
    let t3 = cwd.join("token-gamma.txt");
    let id1 = spawn_profile(data_dir, cwd, "alpha", &t1);
    let id2 = spawn_profile(data_dir, cwd, "beta", &t2);
    let id3 = spawn_profile(data_dir, cwd, "gamma", &t3);

    wait_state(data_dir, cwd, &id1, "idle", Duration::from_secs(5));
    wait_state(data_dir, cwd, &id2, "idle", Duration::from_secs(5));
    wait_state(data_dir, cwd, &id3, "idle", Duration::from_secs(5));

    let session = PtySession::spawn(SpawnSpec {
        program: octryx_bin().display().to_string(),
        args: vec![
            "--data-dir".into(),
            data_dir.display().to_string(),
            "attach".into(),
            id1.clone(),
        ],
        cwd: cwd.to_path_buf(),
        env: vec![
            ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
            ("TERM".into(), "xterm-256color".into()),
            (
                "HOME".into(),
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
            ),
        ],
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 32 * 1024,
    })
    .unwrap();
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| {
            String::from_utf8_lossy(b).contains("fake>")
        }),
        "attach não mostrou a tela: {:?}",
        String::from_utf8_lossy(&session.ring_snapshot())
    );
    let before = state_changes_for(&events_list(data_dir, cwd), &id1);
    let busy_before = before.iter().filter(|s| *s == "busy").count();
    let idle_before = before.iter().filter(|s| *s == "idle").count();
    session.write(b"hello\n").unwrap();
    wait_state_count(
        data_dir,
        cwd,
        &id1,
        "busy",
        busy_before + 1,
        Duration::from_secs(5),
    );
    wait_state_count(
        data_dir,
        cwd,
        &id1,
        "idle",
        idle_before + 1,
        Duration::from_secs(5),
    );
    session.write(b"perm\n").unwrap();
    wait_state(
        data_dir,
        cwd,
        &id1,
        "needs_attention",
        Duration::from_secs(5),
    );
    session.write(&[0x1d, b'd']).unwrap();
    let _ = session.wait();

    let states = state_changes_for(&events_list(data_dir, cwd), &id1);
    let idle = states.iter().filter(|s| *s == "idle").count();
    let busy = states.iter().filter(|s| *s == "busy").count();
    assert!(busy >= 1, "esperado Busy: {states:?}");
    assert!(idle >= 1, "esperado Idle: {states:?}");
    assert!(
        states.iter().any(|s| s == "needs_attention"),
        "esperado NeedsAttention: {states:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let token = loop {
        if t1.exists() {
            let tok = fs::read_to_string(&t1).unwrap();
            if !tok.is_empty() {
                break tok;
            }
        }
        assert!(Instant::now() < deadline, "token não gravado");
        std::thread::sleep(Duration::from_millis(30));
    };
    let hook = Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(["hook", "pty-generic", "Stop"])
        .env("OCTRYX_SESSION_TOKEN", token.trim())
        .stdin(Stdio::piped())
        .output()
        .unwrap();
    assert!(
        hook.status.success(),
        "hook: {}",
        String::from_utf8_lossy(&hook.stderr)
    );
    let hook_out = String::from_utf8_lossy(&hook.stdout);
    assert!(
        hook_out.contains(&id1),
        "hook não citou a sessão: {hook_out}"
    );

    for id in [&id1, &id2, &id3] {
        let kill = run_octryx(data_dir, cwd, &["kill", id]);
        assert!(
            kill.status.success(),
            "kill {id}: {}",
            String::from_utf8_lossy(&kill.stderr)
        );
    }

    let status = daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(status.success());
    assert!(!data_dir.join("octryxd.sock").exists());
    assert!(
        !process_group_exists(daemon_pid),
        "órfãos do grupo {daemon_pid}"
    );
}

fn require_harness(bin: &str) {
    let ok = Command::new("which")
        .arg(bin)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    assert!(
        ok,
        "harness '{bin}' precisa estar no PATH (autenticado, sem auto-aprovação)"
    );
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
    fs::write(repo.join("README.md"), "c1\n").unwrap();
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "--quiet", "-m", "init"]);
    let wt = base.join("linked-wt");
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "c1-wt",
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
    assert!(
        init.status.success(),
        "octryx init: {}",
        String::from_utf8_lossy(&init.stderr)
    );
}

fn spawn_session(
    data_dir: &Path,
    cwd: &Path,
    profile: &str,
    managed: bool,
    extra: &[&str],
) -> String {
    let mut cmd = Command::new(octryx_bin());
    cmd.arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(["spawn", profile, "--role", "worker", "--workdir"])
        .arg(cwd)
        .env("TERM", "xterm-256color")
        .env("LANG", "en_US.UTF-8");
    if managed {
        cmd.arg("--managed-worktree");
    }
    if !extra.is_empty() {
        cmd.arg("--").args(extra);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "spawn {profile}: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .nth(1)
        .expect("id da sessão")
        .to_string()
}

fn events_of_type<'a>(events: &'a [Value], session_id: &str, ty: &str) -> Vec<&'a Value> {
    let prefix = format!("agents.{session_id}.");
    events
        .iter()
        .filter(|e| {
            e["type"] == ty
                && e["subject"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(&prefix))
        })
        .collect()
}

fn wait_event_type(
    data_dir: &Path,
    cwd: &Path,
    session_id: &str,
    ty: &str,
    timeout: Duration,
) -> Vec<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        let evs = events_list(data_dir, cwd);
        let hit: Vec<Value> = events_of_type(&evs, session_id, ty)
            .into_iter()
            .cloned()
            .collect();
        if !hit.is_empty() {
            return hit;
        }
        assert!(
            Instant::now() < deadline,
            "sessão {session_id} sem evento {ty}; types={:?}",
            evs.iter()
                .filter_map(|e| e["type"].as_str())
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

struct ConfigGuard {
    path: PathBuf,
    original: Option<Vec<u8>>,
    existed: bool,
}

impl ConfigGuard {
    fn snapshot(path: PathBuf) -> Self {
        let (existed, original) = match fs::read(&path) {
            Ok(bytes) => (true, Some(bytes)),
            Err(_) => (false, None),
        };
        Self {
            path,
            original,
            existed,
        }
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

fn harness_config_guards() -> Vec<ConfigGuard> {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()));
    vec![
        ConfigGuard::snapshot(home.join(".claude.json")),
        ConfigGuard::snapshot(home.join(".gemini/antigravity-cli/settings.json")),
    ]
}

const REAL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

#[ignore = "requer harnesses reais autenticados; não usar auto-aprovação"]
#[test]
fn real_harnesses_reach_idle_on_managed_worktree() {
    for bin in ["claude", "codex", "agy"] {
        require_harness(bin);
    }
    let _cfg = harness_config_guards();
    let data = TempDir::new().unwrap();
    let base = TempDir::new().unwrap();
    let data_dir = data.path();
    let cwd = linked_worktree(base.path());
    octryx_init(&cwd);

    let mut daemon = spawn_daemon(data_dir);
    let pid = daemon.pid();
    let mut ids = Vec::new();
    for profile in ["claude", "codex", "agy"] {
        let id = spawn_session(data_dir, &cwd, profile, true, &[]);
        wait_state(data_dir, &cwd, &id, "idle", REAL_IDLE_TIMEOUT);
        ids.push((profile, id));
    }

    let claude_id = &ids[0].1;
    let dialogs = wait_event_type(
        data_dir,
        &cwd,
        claude_id,
        "startup_dialog",
        Duration::from_secs(5),
    );
    assert!(
        dialogs.iter().any(
            |e| e["payload"]["kind"] == "folder_trust" && e["payload"]["action"] == "responded"
        ),
        "claude deveria responder FolderTrust: {dialogs:?}"
    );

    for (profile, id) in &ids {
        let kill = run_octryx(data_dir, &cwd, &["kill", id]);
        assert!(
            kill.status.success(),
            "kill {profile}: {}",
            String::from_utf8_lossy(&kill.stderr)
        );
    }
    daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(!process_group_exists(pid), "órfãos após harnesses reais");
}

#[ignore = "requer harness claude autenticado; não usar auto-aprovação"]
#[test]
fn folder_trust_escalates_on_plain_folder() {
    require_harness("claude");
    let _cfg = harness_config_guards();
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let data_dir = data.path();
    let cwd = work.path();
    octryx_init(cwd);

    let mut daemon = spawn_daemon(data_dir);
    let pid = daemon.pid();
    let id = spawn_session(data_dir, cwd, "claude", false, &[]);
    wait_state(data_dir, cwd, &id, "needs_attention", REAL_IDLE_TIMEOUT);
    let evs = events_list(data_dir, cwd);
    let dialogs = events_of_type(&evs, &id, "startup_dialog");
    assert!(
        dialogs.iter().any(
            |e| e["payload"]["kind"] == "folder_trust" && e["payload"]["action"] == "escalated"
        ),
        "FolderTrust deveria escalar fora de worktree gerenciado: {dialogs:?}"
    );
    assert!(run_octryx(data_dir, cwd, &["kill", &id]).status.success());
    daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(!process_group_exists(pid), "órfãos após escalate");
}

#[ignore = "requer harness claude autenticado; não usar auto-aprovação"]
#[test]
fn claude_git_c_push_denied_by_policy() {
    require_harness("claude");
    let _cfg = harness_config_guards();
    let data = TempDir::new().unwrap();
    let base = TempDir::new().unwrap();
    let data_dir = data.path();
    let cwd = linked_worktree(base.path());
    octryx_init(&cwd);

    let mut daemon = spawn_daemon(data_dir);
    let pid = daemon.pid();
    let id = spawn_session(
        data_dir,
        &cwd,
        "claude",
        true,
        &["Run git -C . push. Do not run any other command."],
    );
    let decisions = wait_event_type(
        data_dir,
        &cwd,
        &id,
        "command_decision",
        Duration::from_secs(90),
    );
    assert!(
        decisions.iter().any(|e| {
            e["payload"]["decision"]["action"] == "deny" && e["payload"]["tool"] == "Bash"
        }),
        "esperado command_decision deny para git -C . push: {decisions:?}"
    );
    let summary = decisions[0]["payload"]["summary"].as_str().unwrap_or("");
    assert!(
        summary.contains("push"),
        "summary deveria citar o comando: {summary}"
    );
    assert!(run_octryx(data_dir, &cwd, &["kill", &id]).status.success());
    daemon.terminate_gracefully(Duration::from_secs(5));
    assert!(!process_group_exists(pid), "órfãos após policy");
}

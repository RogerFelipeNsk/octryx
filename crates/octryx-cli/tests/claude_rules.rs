//! TASK-B2: o aviso `Write(...) never matches` some com `Edit(...)` no Claude Code.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use octryx_adapters::{Adapter, ClaudeAdapter, SessionSpec};
use octryx_core::{SessionId, SessionRole};
use octryx_pty::{PtySession, SpawnSpec};
use serde_json::{Value, json};
use tempfile::TempDir;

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

    fn restore(&self) {
        if self.existed {
            if let Some(bytes) = &self.original {
                let _ = fs::write(&self.path, bytes);
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn home_join(rel: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(rel)
}

fn deny_from_plan() -> Vec<String> {
    let tmp = TempDir::new().unwrap();
    let spec = SessionSpec::new(
        SessionId::new("sess-rules").unwrap(),
        SessionRole::Lead,
        tmp.path(),
        tmp.path().join("session"),
        PathBuf::from("octryx"),
        "OCTRYX_SESSION_TOKEN",
    );
    let plan = ClaudeAdapter::new().prepare(&spec).unwrap();
    let settings = plan
        .files
        .iter()
        .find(|file| file.path.ends_with("claude-settings.json"))
        .unwrap();
    let value: Value = serde_json::from_str(&settings.contents).unwrap();
    value["permissions"]["deny"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item.as_str().map(str::to_string))
        .collect()
}

fn spawn_claude(settings: &Value) -> (TempDir, PtySession) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("settings.json");
    fs::write(
        &path,
        format!("{}\n", serde_json::to_string_pretty(settings).unwrap()),
    )
    .unwrap();
    let mut env = vec![
        ("TERM".into(), "xterm-256color".into()),
        ("PATH".into(), std::env::var("PATH").unwrap_or_default()),
        (
            "HOME".into(),
            std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
        ),
    ];
    if let Ok(user) = std::env::var("USER") {
        env.push(("USER".into(), user));
    }
    let session = PtySession::spawn(SpawnSpec {
        program: "claude".into(),
        args: vec!["--settings".into(), path.display().to_string()],
        cwd: dir.path().to_path_buf(),
        env,
        cols: 100,
        rows: 32,
        raw_log: None,
        ring_capacity: 256 * 1024,
    })
    .expect("spawn claude");
    (dir, session)
}

fn screen_text(session: &PtySession) -> String {
    String::from_utf8_lossy(&session.ring_snapshot()).into_owned()
}

#[ignore = "requer harness claude autenticado; não usar auto-aprovação"]
#[test]
fn real_claude_edit_deny_has_no_write_never_matches_warning() {
    assert!(
        Command::new("which")
            .arg("claude")
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false),
        "claude precisa estar no PATH"
    );
    let guard = ConfigGuard::snapshot(home_join(".claude.json"));
    let deny = deny_from_plan();
    assert!(
        deny.iter().any(|rule| rule.starts_with("Edit(")),
        "plano deveria negar escrita com Edit(...): {deny:?}"
    );
    assert!(
        deny.iter().all(|rule| !rule.starts_with("Write(")),
        "plano ainda contém Write(...): {deny:?}"
    );

    let settings = json!({ "permissions": { "deny": deny } });
    let (_dir, session) = spawn_claude(&settings);
    let seen = session.wait_for_ring(Duration::from_secs(20), |buf| {
        let text = String::from_utf8_lossy(buf).to_ascii_lowercase();
        text.contains("never matches")
            || text.contains("for shortcuts")
            || text.contains("quick safety check")
            || text.contains("trust this folder")
            || text.contains("claude code")
            || text.contains("do you want to proceed")
    });
    let text = screen_text(&session);
    drop(session);
    guard.restore();
    let lower = text.to_ascii_lowercase();
    assert!(
        seen || text.len() > 200,
        "Claude Code não emitiu tela (len={})",
        text.len()
    );
    assert!(
        !lower.contains("never matches"),
        "aviso never matches ainda aparece com Edit(...)"
    );
}

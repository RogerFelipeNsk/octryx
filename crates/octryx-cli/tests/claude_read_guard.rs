//! `octryx hook claude-code ReadGuard`: decide sozinho, sem daemon, e nega em qualquer erro.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use octryx_adapters::{Adapter, ClaudeAdapter, SessionSpec};
use octryx_core::{SessionId, SessionRole};
use serde_json::{Value, json};
use tempfile::TempDir;

const SESSION: &str = "11111111-1111-4111-8111-111111111111";

/// Roda pelo shell o comando que o adapter pôs nas settings, como o Claude Code faz.
fn run(command: &str, home: Option<&Path>, stdin: &str) -> Output {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", command])
        .env_remove("HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(home) = home {
        cmd.env("HOME", home);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

#[test]
fn installed_guard_command_decides_without_daemon_for_lead_and_worktree() {
    let tmp = TempDir::new().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let home = root.join("home");
    let repo = root.join("repo");
    let worktree = root.join("worktree");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    git(&repo, &["commit", "--quiet", "--allow-empty", "-m", "i"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "w",
            worktree.to_str().unwrap(),
        ],
    );
    let slug: String = repo
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let memory = home.join(format!(".claude/projects/{slug}/memory/MEMORY.md"));
    let other = home.join(".claude/projects/-outro/memory/MEMORY.md");
    let settings_file = home.join(".claude/settings.json");
    for file in [&memory, &other, &settings_file] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, "x").unwrap();
    }

    // Lead no repositório, lead numa subpasta e worker em worktree usam a mesma memória.
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).unwrap();
    for (role, workdir) in [
        (SessionRole::Lead, &repo),
        (SessionRole::Lead, &sub),
        (SessionRole::Worker, &worktree),
    ] {
        let spec = SessionSpec::new(
            SessionId::new("sess-guard").unwrap(),
            role,
            workdir,
            root.join("session"),
            env!("CARGO_BIN_EXE_octryx"),
            "OCTRYX_SESSION_TOKEN",
        );
        let plan = ClaudeAdapter::new().prepare(&spec).unwrap();
        let settings = plan
            .files
            .iter()
            .find(|file| file.path.ends_with("claude-settings.json"))
            .unwrap();
        let settings: Value = serde_json::from_str(&settings.contents).unwrap();
        let command = settings["hooks"]["PreToolUse"][1]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        let payload = |file: &Path| {
            json!({
                "session_id": SESSION,
                "transcript_path": home.join(format!(".claude/projects/-x/{SESSION}.jsonl")),
                "cwd": workdir,
                "tool_name": "Read",
                "tool_input": { "file_path": file },
            })
            .to_string()
        };

        let ok = run(command, Some(&home), &payload(&memory));
        assert_eq!(ok.status.code(), Some(0), "{ok:?}");
        // Sem saída: a leitura segue pelo fluxo normal de permissões, sem auto-aprovação.
        assert!(ok.stdout.is_empty() && ok.stderr.is_empty(), "{ok:?}");
        for denied in [&other, &settings_file] {
            let out = run(command, Some(&home), &payload(denied));
            assert_eq!(out.status.code(), Some(2), "{out:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("bloqueado pelo Octryx"));
        }
        for broken in ["", "{", "[]"] {
            assert_eq!(run(command, Some(&home), broken).status.code(), Some(2));
        }
        assert_eq!(run(command, None, &payload(&memory)).status.code(), Some(2));
    }
}

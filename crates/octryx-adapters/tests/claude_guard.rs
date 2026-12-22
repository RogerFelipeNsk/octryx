//! Guarda de leitura de `~/.claude`: só memória do projeto e tool-results da sessão.
//! Tudo num HOME temporário.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use octryx_adapters::claude_read_guard;
use serde_json::{Value, json};
use tempfile::TempDir;

const SESSION: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_SESSION: &str = "22222222-2222-4222-8222-222222222222";
const PROJECT: &str = "-work-app";

struct Home {
    _tmp: TempDir,
    home: PathBuf,
}

impl Home {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap().join("home");
        for file in [
            ".claude/settings.json",
            ".claude/.credentials.json",
            ".claude/history.jsonl",
            ".claude/pasta-nova/x.txt",
            ".claude/projects/-work-app/memory/MEMORY.md",
            ".claude/projects/-work-app/memory-old/x.md",
            ".claude/projects/-work-app/11111111-1111-4111-8111-111111111111.jsonl",
            ".claude/projects/-work-app/11111111-1111-4111-8111-111111111111/tool-results/a.txt",
            ".claude/projects/-work-app/11111111-1111-4111-8111-111111111111/subagents/a.jsonl",
            ".claude/projects/-work-app/22222222-2222-4222-8222-222222222222/tool-results/a.txt",
            ".claude/projects/-work-app-2/memory/MEMORY.md",
            ".claude/projects/-outro/memory/MEMORY.md",
            ".claudette/x.txt",
            "app/src/main.rs",
            "app/.claude/settings.json",
        ] {
            let path = home.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        Self { _tmp: tmp, home }
    }

    fn payload(&self, tool: &str, input: Value) -> Value {
        json!({
            "session_id": SESSION,
            "transcript_path": self.home.join(format!(".claude/projects/{PROJECT}/{SESSION}.jsonl")),
            "cwd": self.home.join("app"),
            "tool_name": tool,
            "tool_input": input,
        })
    }

    fn allows(&self, tool: &str, input: Value) -> bool {
        claude_read_guard(&self.payload(tool, input), &self.home, Some(PROJECT)).is_ok()
    }

    fn reads(&self, path: impl AsRef<Path>) -> bool {
        self.allows("Read", json!({ "file_path": path.as_ref() }))
    }

    fn claude(&self, rel: &str) -> PathBuf {
        self.home.join(".claude").join(rel)
    }
}

#[test]
fn reads_only_own_memory_and_own_tool_results() {
    let h = Home::new();
    let own = format!("projects/{PROJECT}/{SESSION}");
    for rel in [
        format!("projects/{PROJECT}/memory/MEMORY.md"),
        format!("projects/{PROJECT}/memory/ainda-nao-existe.md"),
        format!("{own}/tool-results/a.txt"),
        format!("projects/{PROJECT}/memory/../memory/MEMORY.md"),
    ] {
        assert!(h.reads(h.claude(&rel)), "{rel}");
    }
    assert!(h.reads("~/.claude/projects/-work-app/memory/MEMORY.md"));
    for rel in [
        "settings.json".to_string(),
        ".credentials.json".into(),
        "history.jsonl".into(),
        "pasta-nova/x.txt".into(),
        "nao-existe/x".into(),
        format!("{own}.jsonl"),
        format!("{own}/subagents/a.jsonl"),
        format!("projects/{PROJECT}/{OTHER_SESSION}/tool-results/a.txt"),
        format!("projects/{PROJECT}/memory-old/x.md"),
        "projects/-work-app-2/memory/MEMORY.md".into(),
        "projects/-outro/memory/MEMORY.md".into(),
        format!("projects/{PROJECT}/memory/../../-outro/memory/MEMORY.md"),
        format!("{own}/tool-results/../../{OTHER_SESSION}/tool-results/a.txt"),
        format!("projects/{PROJECT}/memory/nada/../../../../settings.json"),
    ] {
        assert!(!h.reads(h.claude(&rel)), "{rel}");
    }
    assert!(!h.reads("~/.claude/settings.json"));
    assert!(!h.reads("../.claude/settings.json"));
}

#[test]
fn paths_outside_harness_home_are_untouched() {
    let h = Home::new();
    for rel in [
        "app/src/main.rs",
        "app/novo.rs",
        "app/.claude/settings.json",
        ".claudette/x.txt",
    ] {
        assert!(h.reads(h.home.join(rel)), "{rel}");
    }
}

#[test]
fn symlinks_cannot_cross_the_boundary() {
    let h = Home::new();
    let memory = h.claude("projects/-work-app/memory");
    // De fora para dentro, por arquivo, pasta e cadeia.
    symlink(h.claude("settings.json"), h.home.join("app/s.json")).unwrap();
    symlink(h.claude(""), h.home.join("app/dir")).unwrap();
    symlink(h.home.join("app/dir"), h.home.join("app/dir2")).unwrap();
    assert!(!h.reads(h.home.join("app/s.json")));
    assert!(!h.reads(h.home.join("app/dir/settings.json")));
    assert!(!h.reads(h.home.join("app/dir2/projects/-outro/memory/MEMORY.md")));
    // `..` depois de um link segue o destino do link, não o texto.
    symlink(&memory, h.home.join("app/mem")).unwrap();
    assert!(h.reads(h.home.join("app/mem/MEMORY.md")));
    assert!(!h.reads(h.home.join("app/mem/../../-outro/memory/MEMORY.md")));
    // Da pasta liberada para outra.
    symlink(
        h.claude("projects/-outro/memory/MEMORY.md"),
        memory.join("l.md"),
    )
    .unwrap();
    assert!(!h.reads(memory.join("l.md")));
    // Link quebrado e laço são dúvida.
    symlink(h.home.join("nada"), h.home.join("app/quebrado")).unwrap();
    symlink(h.home.join("app/laco"), h.home.join("app/laco")).unwrap();
    assert!(!h.reads(h.home.join("app/quebrado")));
    assert!(!h.reads(h.home.join("app/laco")));
}

#[test]
fn allowed_folder_replaced_by_symlink_is_denied() {
    let h = Home::new();
    let memory = h.claude("projects/-work-app/memory");
    fs::remove_dir_all(&memory).unwrap();
    symlink(h.claude("projects/-outro/memory"), &memory).unwrap();
    assert!(!h.reads(memory.join("MEMORY.md")));
}

#[test]
fn symlinked_claude_dir_keeps_the_same_rules() {
    let h = Home::new();
    let real = h.home.join("dotfiles/claude");
    fs::create_dir_all(real.parent().unwrap()).unwrap();
    fs::rename(h.claude(""), &real).unwrap();
    symlink(&real, h.home.join(".claude")).unwrap();
    assert!(h.reads(h.claude("projects/-work-app/memory/MEMORY.md")));
    assert!(!h.reads(h.claude("settings.json")));
    assert!(!h.reads(real.join("settings.json")));
    assert!(!h.allows(
        "Grep",
        json!({"pattern": "x", "path": h.home.join("dotfiles")})
    ));
}

#[test]
fn different_case_is_never_a_way_in() {
    let h = Home::new();
    assert!(!h.reads(h.home.join(".CLAUDE/settings.json")));
    assert!(!h.reads(h.home.join(".Claude/projects/-outro/memory/MEMORY.md")));
}

#[test]
fn searches_are_limited_to_the_same_folders() {
    let h = Home::new();
    let memory = h.claude("projects/-work-app/memory");
    for tool in ["Grep", "Glob"] {
        assert!(h.allows(tool, json!({"pattern": "x"})), "{tool} no cwd");
        assert!(h.allows(tool, json!({"pattern": "x", "path": memory})));
        for denied in [
            h.claude(""),
            h.claude("projects"),
            h.claude("projects/-work-app"),
            h.claude("projects/-outro/memory"),
            h.home.clone(),
            h.home.parent().unwrap().to_path_buf(),
            PathBuf::from("/"),
        ] {
            assert!(
                !h.allows(tool, json!({"pattern": "x", "path": denied})),
                "{tool} {}",
                denied.display()
            );
        }
    }
    let glob = |pattern: String| h.allows("Glob", json!({ "pattern": pattern }));
    assert!(glob("src/**/*.rs".into()));
    assert!(glob(format!("{}/*.md", memory.display())));
    assert!(!glob(format!("{}/**", h.claude("").display())));
    assert!(!glob("~/.claude/**".into()));
    assert!(!glob("~/.clau*/**".into()));
    assert!(!glob("../.claude/*".into()));
    assert!(!glob("src/*/../../../.claude/*".into()));
}

#[test]
fn shell_cannot_name_the_harness_home() {
    let h = Home::new();
    let bash = |command: String| h.allows("Bash", json!({ "command": command }));
    let home = h.home.display();
    for denied in [
        "cat ~/.claude/settings.json".to_string(),
        // A exceção `.md` da `[policy]` não vale para `~/.claude` no Claude Code.
        "cat ~/.claude/projects/-outro/memory/MEMORY.md".into(),
        "cd ~/.claude; cat history.jsonl".into(),
        "cd ~ && cat .claude/projects/-outro/memory/MEMORY.md".into(),
        "cat \"$HOME\"/.claude/x".into(),
        "cat ${HOME}/.cl\\aude/x".into(),
        "cat ~//./.claude/x".into(),
        format!("cat {home}/.claude/x"),
        format!("cat '{home}'/.CLAUDE/x"),
    ] {
        assert!(!bash(denied.clone()), "{denied}");
    }
    for allowed in [
        "cargo test",
        "cat .claude/settings.json",
        "ls ~/.claudette",
        "cat ~/app/.claude/settings.json",
    ] {
        assert!(bash(allowed.into()), "{allowed}");
    }
}

#[test]
fn doubtful_payloads_fail_closed() {
    let h = Home::new();
    let memory = h.claude("projects/-work-app/memory/MEMORY.md");
    let results = h.claude(&format!("projects/{PROJECT}/{SESSION}/tool-results/a.txt"));
    let check = |payload: &Value, project: Option<&str>| {
        claude_read_guard(payload, &h.home, project).is_ok()
    };
    assert!(!check(&Value::Null, Some(PROJECT)));
    assert!(!check(&json!({"tool_name": "Read"}), Some(PROJECT)));
    assert!(!h.allows("Read", json!({})));
    let mut payload = h.payload("Read", json!({ "file_path": memory }));
    assert!(check(&payload, Some(PROJECT)));
    for project in [
        None,
        Some(""),
        Some(".."),
        Some("../projects/-outro"),
        Some("-outro"),
    ] {
        assert!(!check(&payload, project), "{project:?}");
    }
    // `transcript_path` que não corresponde à sessão não libera tool-results.
    payload["tool_input"]["file_path"] = json!(results);
    assert!(check(&payload, Some(PROJECT)));
    for transcript in [
        h.claude(&format!("projects/{PROJECT}/{OTHER_SESSION}.jsonl")),
        h.claude(&format!("projects/{PROJECT}/x/{SESSION}.jsonl")),
        h.claude(&format!("projects/{PROJECT}/../{PROJECT}/{SESSION}.jsonl")),
        h.home.join(format!("{SESSION}.jsonl")),
    ] {
        payload["transcript_path"] = json!(transcript);
        assert!(!check(&payload, Some(PROJECT)), "{}", transcript.display());
    }
}

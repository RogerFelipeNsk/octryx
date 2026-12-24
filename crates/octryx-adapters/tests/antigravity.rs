//! Plano de spawn e detector do Antigravity.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use octryx_adapters::{
    AGY_TESTED_VERSION, Adapter, AntigravityAdapter, HookEvent, SessionSpec, StateDetector,
    TrustEntry, cleanup, materialize, parse_hook, replay_path,
};
use octryx_core::api::{HookAction, HookDecision};
use octryx_core::{ScreenView, SessionId, SessionRole, SessionState, StateSource};
use serde_json::Value;

fn spec(workdir: &std::path::Path, session_dir: &std::path::Path) -> SessionSpec {
    let mut spec = SessionSpec::new(
        SessionId::new("sess-1").unwrap(),
        SessionRole::Worker,
        workdir,
        session_dir,
        PathBuf::from("/opt/octryx bin"),
        "OCTRYX_SESSION_TOKEN",
    );
    spec.extra_args = vec!["--mode".into(), "accept-edits".into()];
    spec
}

fn git_repo(path: &std::path::Path) {
    fs::create_dir_all(path).unwrap();
    Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(path)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
}

#[test]
fn spawn_plan_writes_agents_and_cleanup_restores_the_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    git_repo(&workdir);
    fs::write(workdir.join("keep.txt"), "user\n").unwrap();
    fs::create_dir_all(workdir.join(".agents")).unwrap();
    fs::write(workdir.join(".agents/user-kept.md"), "notas\n").unwrap();
    let session_dir = tmp.path().join("session");
    let spec = spec(&workdir, &session_dir);
    let adapter = AntigravityAdapter::new();
    assert_eq!(adapter.id(), "antigravity");
    assert_eq!(adapter.version_args(), &["--version"]);
    assert!(adapter.check_version(AGY_TESTED_VERSION).warning.is_none());
    assert_eq!(
        adapter.check_version(AGY_TESTED_VERSION).tested_version,
        AGY_TESTED_VERSION
    );

    let plan = adapter.prepare(&spec).unwrap();
    assert!(
        plan.warnings
            .iter()
            .all(|w| !w.contains("fica vazio no plano"))
    );
    assert_eq!(plan.program, "agy");
    assert_eq!(plan.args[0], "--settings");
    let settings: Value = serde_json::from_str(&plan.args[1]).unwrap();
    assert!(settings.get("trustedWorkspaces").is_none());
    assert!(
        settings["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .any(|rule| rule.as_str() == Some("command(git push)"))
    );
    let allow = settings["permissions"]["allow"].as_array().unwrap();
    assert!(
        allow
            .iter()
            .any(|rule| rule.as_str() == Some("mcp(octryx*)")),
        "{allow:?}"
    );
    assert!(
        allow
            .iter()
            .any(|rule| rule.as_str() == Some("mcp(octryx_octryx/ask)")),
        "{allow:?}"
    );
    assert_eq!(
        &plan.args[plan.args.len() - 2..],
        ["--mode".to_string(), "accept-edits".to_string()]
    );
    assert_eq!(
        plan.env.get("OCTRYX_SESSION_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        plan.env.get("SHELL").map(String::as_str),
        Some(octryx_adapters::explicit_shell().as_str())
    );
    assert_eq!(plan.env.len(), 2);
    assert!(
        plan.warnings
            .iter()
            .all(|warning| !warning.contains("preservado"))
    );
    materialize(&plan, &spec).unwrap();

    let hooks = fs::read_to_string(workdir.join(".agents/hooks.json")).unwrap();
    let hooks_json: Value = serde_json::from_str(&hooks).unwrap();
    assert_eq!(hooks_json["octryx"]["_octryx"], "sess-1");
    let command = hooks_json["octryx"]["PreInvocation"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(command, "'/opt/octryx bin' hook antigravity PreInvocation");
    let pretool = hooks_json["octryx"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(
        pretool,
        "'/opt/octryx bin' hook --deadline-secs 130 antigravity PreToolUse"
    );
    assert_eq!(
        hooks_json["octryx"]["PreToolUse"][0]["hooks"][0]["timeout"],
        140
    );
    assert_eq!(hooks_json["octryx"]["PreInvocation"][0]["timeout"], 140);
    assert!(hooks_json["octryx"]["Stop"][0].get("timeout").is_none());
    let mcp: Value = serde_json::from_str(
        &fs::read_to_string(workdir.join(".agents/plugins/octryx/mcp_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(mcp["mcpServers"]["octryx"]["command"], "/opt/octryx bin");
    assert_eq!(mcp["mcpServers"]["octryx"]["timeout"], 300_000);
    for slug in ["start", "dispatch", "ask", "status", "pause", "end"] {
        let skill = fs::read_to_string(
            workdir.join(format!(".agents/plugins/octryx/skills/{slug}/SKILL.md")),
        )
        .unwrap();
        assert!(skill.contains("# _octryx: sess-1"), "{slug}");
    }
    let start =
        fs::read_to_string(workdir.join(".agents/plugins/octryx/skills/start/SKILL.md")).unwrap();
    assert!(start.contains("get_playbook"));
    assert!(start.contains("octryx_octryx"));
    let dispatch =
        fs::read_to_string(workdir.join(".agents/plugins/octryx/skills/dispatch/SKILL.md"))
            .unwrap();
    assert!(dispatch.contains("octryx_octryx"));
    assert!(dispatch.contains("spawn_agent"));
    let pause =
        fs::read_to_string(workdir.join(".agents/plugins/octryx/skills/pause/SKILL.md")).unwrap();
    assert!(pause.contains("pause_run"));
    let end =
        fs::read_to_string(workdir.join(".agents/plugins/octryx/skills/end/SKILL.md")).unwrap();
    assert!(end.contains("end_run"));
    assert_eq!(
        fs::read_to_string(workdir.join(".agents/user-kept.md")).unwrap(),
        "notas\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("keep.txt")).unwrap(),
        "user\n"
    );
    let exclude = fs::read_to_string(workdir.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(".agents/hooks.json"));
    assert!(exclude.contains(".agents/plugins/octryx/"));

    cleanup(&plan, &spec).unwrap();
    assert!(!workdir.join(".agents/hooks.json").exists());
    assert!(!workdir.join(".agents/plugins").exists());
    assert_eq!(
        fs::read_to_string(workdir.join(".agents/user-kept.md")).unwrap(),
        "notas\n"
    );
    assert_eq!(
        fs::read_to_string(workdir.join("keep.txt")).unwrap(),
        "user\n"
    );
    let exclude = fs::read_to_string(workdir.join(".git/info/exclude")).unwrap_or_default();
    assert!(!exclude.contains("octryx"));
    assert!(!exclude.contains("hooks.json"));
}

#[test]
fn managed_worktree_passes_logical_and_resolved_trusted_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let logical = PathBuf::from("/tmp").join(format!("octryx-b1-{}", std::process::id()));
    fs::create_dir_all(&logical).unwrap();
    let _cleanup = scopeguard_remove(&logical);
    let mut spec = spec(&logical, &tmp.path().join("session"));
    spec.managed_worktree = true;
    let plan = AntigravityAdapter::new().prepare(&spec).unwrap();
    assert_eq!(plan.args[0], "--settings");
    let settings: Value = serde_json::from_str(&plan.args[1]).unwrap();
    let paths: Vec<String> = settings["trustedWorkspaces"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let logical_s = logical.display().to_string();
    assert!(
        paths.iter().any(|path| path == &logical_s),
        "faltou o caminho lógico {logical_s} em {paths:?}"
    );
    let resolved = fs::canonicalize(&logical).unwrap().display().to_string();
    if resolved != logical_s {
        assert!(
            paths.iter().any(|path| path == &resolved),
            "faltou o caminho resolvido {resolved} em {paths:?}"
        );
    }
}

fn scopeguard_remove(path: &std::path::Path) -> impl Drop {
    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    Guard(path.to_path_buf())
}

#[test]
fn existing_user_hooks_are_kept_and_screen_detects_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    git_repo(&workdir);
    fs::create_dir_all(workdir.join(".agents")).unwrap();
    let user_hooks = "{\n  \"user\": {}\n}\n";
    fs::write(workdir.join(".agents/hooks.json"), user_hooks).unwrap();
    fs::write(workdir.join(".agents/user-kept.md"), "notas\n").unwrap();
    let before = fs::read(workdir.join(".agents/hooks.json")).unwrap();
    let spec = spec(&workdir, &tmp.path().join("session"));
    let plan = AntigravityAdapter::new().prepare(&spec).unwrap();
    assert!(
        plan.warnings
            .iter()
            .any(|warning| warning.contains("preservado"))
    );
    assert!(
        plan.files
            .iter()
            .all(|file| file.path != std::path::Path::new(".agents/hooks.json"))
    );
    assert!(
        !plan
            .git_exclude
            .iter()
            .any(|line| line == ".agents/hooks.json")
    );
    materialize(&plan, &spec).unwrap();
    assert_eq!(
        fs::read(workdir.join(".agents/hooks.json")).unwrap(),
        before
    );

    let mut detector = AntigravityAdapter::new().detector(&spec);
    assert_eq!(
        detector
            .on_screen(&Lines("generating a reply"))
            .unwrap()
            .state,
        SessionState::Busy
    );
    assert_eq!(
        detector.on_screen(&Lines("? for shortcuts")).unwrap().state,
        SessionState::Idle
    );
    let attention = detector
        .on_screen(&Lines("Requesting permission for:\nRun this command?"))
        .unwrap();
    assert_eq!(attention.state, SessionState::NeedsAttention);
    assert_eq!(attention.source, StateSource::Screen);

    cleanup(&plan, &spec).unwrap();
    assert_eq!(
        fs::read(workdir.join(".agents/hooks.json")).unwrap(),
        before
    );
    assert_eq!(
        fs::read_to_string(workdir.join(".agents/user-kept.md")).unwrap(),
        "notas\n"
    );
    assert!(!workdir.join(".agents/plugins").exists());
}

#[test]
fn hooks_drive_busy_and_idle_when_the_file_is_ours() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    let spec = spec(&workdir, &tmp.path().join("session"));
    let mut detector = AntigravityAdapter::new().detector(&spec);
    assert!(detector.on_screen(&Lines("generating a reply")).is_none());
    assert_eq!(hook(&mut *detector, "PreInvocation"), SessionState::Busy);
    assert!(detector.on_screen(&Lines("? for shortcuts")).is_none());
    assert_eq!(
        detector
            .on_screen(&Lines("Run this command?"))
            .unwrap()
            .state,
        SessionState::NeedsAttention
    );
    let back = detector.on_screen(&Lines("? for shortcuts")).unwrap();
    assert_eq!(back.state, SessionState::Idle);
    assert_eq!(back.source, StateSource::Screen);
    assert!(
        detector.on_hook(&hook_event("Stop")).is_none(),
        "Stop depois de Idle na tela não reemite (G6)"
    );
    let event = parse_conversation();
    let parsed = octryx_adapters::parse_hook("agy", "PreInvocation", &event).unwrap();
    assert_eq!(parsed.harness, "antigravity");
    assert_eq!(parsed.native_session_id.as_deref(), Some("conversation-1"));
}

#[test]
fn agy_harness_permission_prompts_need_response_options_and_restore_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    let spec = spec(&workdir, &tmp.path().join("session"));
    for prompt in [
        "Allow access to this file?",
        "Allow access to this URL?",
        "Allow calling this tool?",
    ] {
        let mut detector = AntigravityAdapter::new().detector(&spec);
        assert_eq!(hook(&mut *detector, "PreInvocation"), SessionState::Busy);
        assert!(detector.on_screen(&Lines(prompt)).is_none());
        let full: &'static str =
            Box::leak(format!("{prompt}\nYes, allow once\nNo, deny access").into_boxed_str());
        assert_eq!(
            detector.on_screen(&Lines(full)).unwrap().state,
            SessionState::NeedsAttention
        );
        assert!(
            detector.on_screen(&Lines(full)).is_none(),
            "a tela é relida com o pedido ainda aberto"
        );
        assert_eq!(
            detector.on_screen(&Lines("Generating...")).unwrap().state,
            SessionState::Busy
        );
        assert_eq!(hook(&mut *detector, "Stop"), SessionState::Idle);
    }
}

#[test]
fn hook_command_quotes_space_and_apostrophe() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    let mut spec = spec(&workdir, &tmp.path().join("session"));
    spec.octryx_bin = PathBuf::from("/Applications/My Support/octryx'bin");
    let plan = AntigravityAdapter::new().prepare(&spec).unwrap();
    let hooks = plan
        .files
        .iter()
        .find(|file| file.path.ends_with("hooks.json"))
        .unwrap();
    let value: Value = serde_json::from_str(&hooks.contents).unwrap();
    assert_eq!(
        value["octryx"]["Stop"][0]["command"].as_str().unwrap(),
        "'/Applications/My Support/octryx'\"'\"'bin' hook antigravity Stop"
    );
}

#[test]
fn pretool_hook_timeout_follows_approval_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(
        workdir.join("octryx.toml"),
        "[notify]\ncommand = []\n[policy]\napproval_timeout_seconds = 1\n",
    )
    .unwrap();
    let spec = spec(&workdir, &tmp.path().join("session"));
    let plan = AntigravityAdapter::new().prepare(&spec).unwrap();
    let hooks = plan
        .files
        .iter()
        .find(|file| file.path.ends_with("hooks.json"))
        .unwrap();
    let value: Value = serde_json::from_str(&hooks.contents).unwrap();
    assert_eq!(value["octryx"]["PreToolUse"][0]["hooks"][0]["timeout"], 140);
    assert_eq!(value["octryx"]["PreInvocation"][0]["timeout"], 140);
    assert!(value["octryx"]["Stop"][0].get("timeout").is_none());
}

#[test]
fn real_session_fixture_replays_idle_busy_attention_and_exit() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/antigravity/session.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let mut names = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let value: Value = serde_json::from_str(trimmed).unwrap();
        if value["kind"] != "hook" {
            continue;
        }
        let stdin = serde_json::to_vec(&value["data"]["payload"]).unwrap();
        let name = value["data"]["name"].as_str().unwrap();
        let event = parse_hook("agy", name, &stdin).unwrap();
        assert_eq!(event.harness, "antigravity");
        assert_eq!(event.native_session_id.as_deref(), Some("conversation-1"));
        names.push(event.name);
    }
    assert_eq!(
        names,
        vec![
            "SessionStart".to_string(),
            "PreInvocation".to_string(),
            "Stop".to_string()
        ]
    );

    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = AntigravityAdapter::new().detector(&spec);
    let changes = replay_path(&mut *detector, &path).unwrap();
    let states: Vec<_> = changes.iter().map(|change| change.state).collect();
    assert_eq!(
        states,
        vec![
            SessionState::Idle,
            SessionState::Busy,
            SessionState::Idle,
            SessionState::NeedsAttention,
            SessionState::Idle,
            SessionState::Exited { code: Some(0) },
        ]
    );
    assert_eq!(changes[0].source, StateSource::Hook);
    assert_eq!(changes[3].source, StateSource::Screen);
    assert_eq!(changes[4].source, StateSource::Screen);
    assert_eq!(changes[5].source, StateSource::Process);
}

fn hook(detector: &mut dyn StateDetector, name: &str) -> SessionState {
    detector.on_hook(&hook_event(name)).unwrap().state
}

fn hook_event(name: &str) -> HookEvent {
    HookEvent {
        harness: "antigravity".into(),
        name: name.into(),
        native_session_id: Some("conversation-1".into()),
        payload: serde_json::json!({
            "conversationId": "conversation-1",
            "hookEventName": name,
            "cwd": "/work"
        }),
    }
}

fn parse_conversation() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "conversationId": "conversation-1",
        "hookEventName": "PreInvocation",
        "cwd": "/work"
    }))
    .unwrap()
}

struct Lines(&'static str);

impl ScreenView for Lines {
    fn size(&self) -> (u16, u16) {
        (80, 24)
    }
    fn row_text(&self, row: u16) -> String {
        self.0
            .lines()
            .nth(usize::from(row))
            .unwrap_or("")
            .to_string()
    }
    fn cursor(&self) -> (u16, u16) {
        (0, 0)
    }
}

fn decision(action: HookAction, reason: &str) -> HookDecision {
    HookDecision {
        action,
        reason: reason.to_string(),
        rule: Some("test".into()),
    }
}

#[test]
fn hook_output_emits_decision_json_for_pretool() {
    let adapter = AntigravityAdapter::new();
    let allow = adapter.hook_output("PreToolUse", Some(&decision(HookAction::Allow, "ok")));
    assert_eq!(allow.exit_code, 0);
    assert!(allow.stdout.contains(r#""decision":"allow""#));
    let deny = adapter.hook_output(
        "PreToolUse",
        Some(&decision(HookAction::Deny, "git push bloqueado")),
    );
    assert!(deny.stdout.contains(r#""decision":"deny""#));
    assert!(deny.stdout.contains("git push bloqueado"));
    let ask = adapter.hook_output(
        "PreToolUse",
        Some(&decision(HookAction::Ask, "requer aprovação humana")),
    );
    assert!(ask.stdout.contains(r#""decision":"ask""#));
    let other = adapter.hook_output("Stop", Some(&decision(HookAction::Deny, "x")));
    assert!(other.stdout.is_empty());
}

#[test]
fn trust_on_temp_settings_preserves_other_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = spec(tmp.path(), &tmp.path().join("session"));
    let adapter = AntigravityAdapter::new();
    assert!(
        adapter
            .trust_entries(&spec)
            .iter()
            .all(|entry| entry.config_file.ends_with("settings.json"))
    );
    let copy = tmp.path().join("settings.json");
    fs::write(
        &copy,
        serde_json::to_string_pretty(&serde_json::json!({
            "model": "keep-me",
            "trustedWorkspaces": ["/tmp/example/wt", "/tmp/example/keep"]
        }))
        .unwrap(),
    )
    .unwrap();
    let entry = TrustEntry {
        config_file: copy.clone(),
        key: "/tmp/example/wt".into(),
    };
    assert!(adapter.trust_entry_exists(&entry).unwrap());
    adapter.forget_trust(&entry).unwrap();
    assert!(!adapter.trust_entry_exists(&entry).unwrap());
    let root: Value = serde_json::from_str(&fs::read_to_string(&copy).unwrap()).unwrap();
    assert_eq!(root["model"], "keep-me");
    assert_eq!(
        root["trustedWorkspaces"],
        serde_json::json!(["/tmp/example/keep"])
    );
}

/// EXEC-011 (L1): quem aceita entrada durante o turno recebe a instrução de pausa sem esperar o ocioso.
#[test]
fn input_while_busy_capability_per_adapter() {
    use octryx_adapters::{ClaudeAdapter, CodexAdapter};
    assert!(AntigravityAdapter::new().accepts_input_while_busy());
    assert!(CodexAdapter::new().accepts_input_while_busy());
    assert!(ClaudeAdapter::new().accepts_input_while_busy());
    let generic = octryx_adapters::GenericAdapter::new(
        "sh",
        r"\$ $",
        None,
        std::time::Duration::from_millis(500),
    )
    .unwrap();
    assert!(!generic.accepts_input_while_busy());
}

#[test]
fn os_sandbox_turns_off_the_agy_terminal_sandbox_and_keeps_the_other_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    git_repo(&workdir);
    let mut plan = AntigravityAdapter
        .prepare(&spec(&workdir, &tmp.path().join("session")))
        .unwrap();
    let pos = plan.args.iter().position(|a| a == "--settings").unwrap();
    let before: Value = serde_json::from_str(&plan.args[pos + 1]).unwrap();
    assert!(before.get("enableTerminalSandbox").is_none());
    plan.args.push("--server=true".to_string());
    AntigravityAdapter.adapt_plan_for_os_sandbox(&mut plan);
    // Um servidor compartilhado executaria os comandos fora do sandbox.
    assert!(plan.args.contains(&"--no-server".to_string()));
    assert!(!plan.args.iter().any(|a| a.starts_with("--server")));
    assert!(plan.warnings.iter().any(|w| w.contains("--server")));
    let pos = plan.args.iter().position(|a| a == "--settings").unwrap();
    let after: Value = serde_json::from_str(&plan.args[pos + 1]).unwrap();
    assert_eq!(after["enableTerminalSandbox"], Value::Bool(false));
    let role = plan
        .files
        .iter()
        .find(|f| f.path.ends_with("skills/role/SKILL.md"))
        .unwrap();
    assert!(
        role.contents
            .contains("Nesta sessão, use `BypassSandbox: true`")
    );
    assert_eq!(after["permissions"], before["permissions"]);
    assert_eq!(plan.args[plan.args.len() - 2..], ["--mode", "accept-edits"]);
}

#[test]
fn role_briefing_is_a_plugin_skill_for_lead_and_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    git_repo(&workdir);
    let adapter = AntigravityAdapter::new();
    let mut lead = spec(&workdir, &tmp.path().join("session"));
    lead.role = SessionRole::Lead;
    let plan = adapter.prepare(&lead).unwrap();
    let skill = plan
        .files
        .iter()
        .find(|f| f.path.ends_with("skills/role/SKILL.md"))
        .expect("skill de papel");
    assert!(
        !skill
            .contents
            .contains("Nesta sessão, use `BypassSandbox: true`")
    );
    assert!(skill.contents.starts_with("---\nname: role\n"));
    assert!(skill.contents.contains("LEAD"));
    assert!(skill.contents.contains("octryx_octryx"));

    let mut worker = spec(&workdir, &tmp.path().join("worker-session"));
    worker.role = SessionRole::Worker;
    let plan = adapter.prepare(&worker).unwrap();
    let skill = plan
        .files
        .iter()
        .find(|f| f.path.ends_with("skills/role/SKILL.md"))
        .expect("skill de papel");
    assert!(
        !skill
            .contents
            .contains("Nesta sessão, use `BypassSandbox: true`")
    );
}

#[test]
fn lead_no_sandbox_do_octryx_sai_do_modo_auto_salvo_escolha_do_usuario() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    git_repo(&workdir);
    let mode_count = |active: bool, extra: &[&str]| {
        let mut lead = spec(&workdir, &tmp.path().join("session"));
        lead.role = SessionRole::Lead;
        lead.lead_sandbox_active = active;
        lead.extra_args = extra.iter().map(ToString::to_string).collect();
        let args = AntigravityAdapter::new().prepare(&lead).unwrap().args;
        args.windows(2)
            .filter(|w| w[0] == "--mode" && w[1] == "accept-edits")
            .count()
    };
    assert_eq!(mode_count(true, &[]), 1);
    assert_eq!(mode_count(false, &[]), 0);
    assert_eq!(mode_count(true, &["--mode", "plan"]), 0);
    assert_eq!(mode_count(true, &["--mode=auto"]), 0);
}

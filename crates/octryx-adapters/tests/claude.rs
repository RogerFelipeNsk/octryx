//! Plano de spawn e detector do Claude Code.

use std::fs;
use std::path::PathBuf;

use octryx_adapters::{
    Adapter, CLAUDE_TESTED_VERSION, ClaudeAdapter, FileLocation, HookEvent, SessionSpec,
    StateDetector, TrustEntry, cleanup, materialize, parse_hook, replay_path,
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
    spec.native_session_id = Some("session-1".into());
    spec.extra_args = vec!["--permission-mode".into(), "manual".into()];
    spec
}

#[test]
fn spawn_plan_writes_only_session_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    let session_dir = tmp.path().join("session");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(workdir.join("keep.txt"), "user\n").unwrap();
    let spec = spec(&workdir, &session_dir);
    let adapter = ClaudeAdapter::new();
    assert_eq!(adapter.id(), "claude-code");
    assert_eq!(adapter.version_args(), &["--version"]);
    assert!(
        adapter
            .check_version("2.1.353 (Claude Code)")
            .warning
            .is_none()
    );
    assert_eq!(
        adapter
            .check_version("2.1.353 (Claude Code)")
            .tested_version,
        CLAUDE_TESTED_VERSION
    );
    assert!(adapter.check_version("2.1.400").warning.is_some());

    let plan = adapter.prepare(&spec).unwrap();
    assert!(
        plan.warnings
            .iter()
            .all(|w| !w.contains("fica vazio no plano"))
    );
    assert_eq!(plan.program, "claude");
    assert!(plan.git_exclude.is_empty());
    assert!(
        plan.files
            .iter()
            .all(|file| file.location == FileLocation::SessionDir && file.marker)
    );
    assert_eq!(
        plan.env.get("OCTRYX_SESSION_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        plan.env.get("SHELL").map(String::as_str),
        Some(octryx_adapters::explicit_shell().as_str())
    );
    assert_eq!(
        plan.env
            .get("CLAUDE_CODE_DISABLE_FILE_MENTIONS")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(plan.env.len(), 3);
    assert_eq!(
        &plan.args[plan.args.len() - 2..],
        ["--permission-mode".to_string(), "manual".to_string()]
    );
    assert!(
        plan.args
            .windows(2)
            .any(|pair| pair[0] == "--session-id" && pair[1] == "session-1")
    );
    assert!(plan.args.iter().any(|arg| arg == "--strict-mcp-config"));

    materialize(&plan, &spec).unwrap();
    assert_eq!(
        fs::read_to_string(workdir.join("keep.txt")).unwrap(),
        "user\n"
    );
    assert_eq!(fs::read_dir(&workdir).unwrap().count(), 1);

    let settings: Value = serde_json::from_str(
        &fs::read_to_string(session_dir.join("claude-settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(settings["_octryx"], "sess-1");
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PermissionRequest",
        "Notification",
        "Stop",
        "StopFailure",
        "SessionEnd",
    ] {
        let command = settings["hooks"][event][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(
            command.contains(&if event == "PreToolUse" {
                format!("hook --deadline-secs 130 claude-code {event}")
            } else {
                format!("hook claude-code {event}")
            }),
            "{command}"
        );
        assert!(command.contains("'/opt/octryx bin'"), "{command}");
    }
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["hooks"][0]["onFailure"],
        "block"
    );
    assert_eq!(settings["hooks"]["PermissionRequest"][0]["matcher"], "*");
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["matcher"],
        "Bash|Edit|Write|MultiEdit|NotebookEdit|mcp__.*"
    );
    // O matcher é uma regex ancorada: cobre MCP e NotebookEdit, mas não as ferramentas de leitura.
    let matcher = settings["hooks"]["PreToolUse"][0]["matcher"]
        .as_str()
        .unwrap();
    let re = regex::Regex::new(&format!("^(?:{matcher})$")).unwrap();
    for tool in ["NotebookEdit", "mcp__outro__criar", "mcp__octryx__status"] {
        assert!(re.is_match(tool), "{tool}");
    }
    for tool in ["Read", "Grep", "Glob", "NotebookRead", "WebFetch"] {
        assert!(!re.is_match(tool), "{tool}");
    }
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"],
        140
    );
    assert!(
        settings["hooks"]["Stop"][0]["hooks"][0]
            .get("timeout")
            .is_none()
    );
    assert!(settings["hooks"]["Stop"][0].get("matcher").is_none());
    assert!(
        settings["hooks"]["StopFailure"][0]["hooks"][0]
            .get("timeout")
            .is_none()
    );
    assert!(settings["hooks"]["StopFailure"][0].get("matcher").is_none());
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    assert!(
        deny.iter()
            .any(|rule| rule.as_str() == Some("Bash(git push *)"))
    );
    assert!(
        deny.iter()
            .any(|rule| rule.as_str() == Some("Edit(~/.claude/**)"))
    );
    assert!(
        deny.iter()
            .all(|rule| !rule.as_str().is_some_and(|s| s.starts_with("Write(")))
    );
    assert!(
        deny.iter()
            .any(|rule| rule.as_str() == Some("Edit(~/.claude/**)"))
    );
    assert!(
        deny.iter()
            .all(|rule| !rule.as_str().unwrap_or("").starts_with("Write("))
    );

    let mcp: Value =
        serde_json::from_str(&fs::read_to_string(session_dir.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["octryx"]["command"], "/opt/octryx bin");
    assert_eq!(mcp["mcpServers"]["octryx"]["args"][0], "mcp");
    assert_eq!(mcp["mcpServers"]["octryx"]["timeout"], 300_000);
    let plugin: Value = serde_json::from_str(
        &fs::read_to_string(session_dir.join("plugin/.claude-plugin/plugin.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(plugin["name"], "octryx");
    for slug in ["start", "dispatch", "ask", "status", "pause", "end"] {
        let command_md =
            fs::read_to_string(session_dir.join(format!("plugin/commands/{slug}.md"))).unwrap();
        assert!(command_md.contains("# _octryx: sess-1"), "{slug}");
        assert!(command_md.contains("---"), "{slug}");
    }
    let start = fs::read_to_string(session_dir.join("plugin/commands/start.md")).unwrap();
    assert!(start.contains("get_playbook"));
    let dispatch = fs::read_to_string(session_dir.join("plugin/commands/dispatch.md")).unwrap();
    assert!(dispatch.contains("create_task"));
    assert!(dispatch.contains("spawn_agent"));
    let pause = fs::read_to_string(session_dir.join("plugin/commands/pause.md")).unwrap();
    assert!(pause.contains("pause_run"));
    let end = fs::read_to_string(session_dir.join("plugin/commands/end.md")).unwrap();
    assert!(end.contains("end_run"));

    cleanup(&plan, &spec).unwrap();
    assert!(!session_dir.join("claude-settings.json").exists());
    assert!(!session_dir.join("plugin").exists());
    assert!(workdir.join("keep.txt").is_file());
}

#[test]
fn pretool_hook_timeout_follows_approval_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("work");
    let session_dir = tmp.path().join("session");
    fs::create_dir_all(&workdir).unwrap();
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        workdir.join("octryx.toml"),
        "[notify]\ncommand = []\n[policy]\napproval_timeout_seconds = 1\n",
    )
    .unwrap();
    let spec = spec(&workdir, &session_dir);
    let plan = ClaudeAdapter::new().prepare(&spec).unwrap();
    let settings: Value = serde_json::from_str(
        &plan
            .files
            .iter()
            .find(|file| file.path.ends_with("claude-settings.json"))
            .unwrap()
            .contents,
    )
    .unwrap();
    assert_eq!(
        settings["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"],
        140
    );
}

#[test]
fn missing_native_id_becomes_uuid() {
    let tmp = tempfile::tempdir().unwrap();
    let mut spec = spec(tmp.path(), &tmp.path().join("session"));
    spec.native_session_id = None;
    let plan = ClaudeAdapter::new().prepare(&spec).unwrap();
    let id = plan
        .args
        .windows(2)
        .find(|pair| pair[0] == "--session-id")
        .unwrap()[1]
        .as_str();
    let parts: Vec<_> = id.split('-').collect();
    assert_eq!(parts.len(), 5, "{id}");
    assert_eq!(
        parts.iter().map(|part| part.len()).collect::<Vec<_>>(),
        vec![8, 4, 4, 4, 12]
    );
}

#[test]
fn hooks_drive_the_expected_sequence_and_screen_is_fallback() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = ClaudeAdapter::new().detector(&spec);
    assert_eq!(hook(&mut *detector, "SessionStart"), SessionState::Idle);
    assert_eq!(hook(&mut *detector, "UserPromptSubmit"), SessionState::Busy);
    assert!(detector.on_screen(&Lines("for shortcuts")).is_none());
    assert_eq!(hook(&mut *detector, "Stop"), SessionState::Idle);
    assert_eq!(
        hook(&mut *detector, "PermissionRequest"),
        SessionState::NeedsAttention
    );
    let idle = detector
        .on_screen(&Lines("for shortcuts"))
        .expect("volta ao prompt depois do cancelamento");
    assert_eq!(idle.state, SessionState::Idle);
    assert_eq!(idle.source, StateSource::Screen);
    // `/resume` e `/clear` do Claude disparam SessionEnd com o processo vivo.
    assert!(detector.on_hook(&event("SessionEnd")).is_none());
    assert_eq!(hook(&mut *detector, "UserPromptSubmit"), SessionState::Busy);
    let exited = detector
        .on_exit(Some(0))
        .expect("saída do processo encerra");
    assert_eq!(exited.state, SessionState::Exited { code: Some(0) });
    assert_eq!(exited.source, StateSource::Process);
    assert!(detector.on_hook(&event("Stop")).is_none());

    let mut fresh = ClaudeAdapter::new().detector(&spec);
    let attention = fresh.on_screen(&Lines("Do you want to proceed?")).unwrap();
    assert_eq!(attention.state, SessionState::NeedsAttention);
    assert_eq!(attention.source, StateSource::Screen);
    let boot = fresh.on_screen(&Lines("manual mode on")).unwrap();
    assert_eq!(boot.state, SessionState::Idle);
}

#[test]
fn real_session_fixture_replays_idle_busy_attention_and_session_end_keeps_state() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/claude-code/session.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let mut hook_payloads = 0;
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let value: Value = serde_json::from_str(trimmed).unwrap();
        if value["kind"] != "hook" {
            continue;
        }
        let name = value["data"]["name"].as_str().unwrap();
        let stdin = serde_json::to_vec(&value["data"]["payload"]).unwrap();
        let event = parse_hook("claude", name, &stdin).unwrap();
        assert_eq!(event.harness, "claude-code");
        assert_eq!(event.name, name);
        assert_eq!(event.native_session_id.as_deref(), Some("session-1"));
        hook_payloads += 1;
    }
    assert_eq!(hook_payloads, 6);

    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = ClaudeAdapter::new().detector(&spec);
    let changes = replay_path(&mut *detector, &path).unwrap();
    let states: Vec<_> = changes.iter().map(|change| change.state).collect();
    assert_eq!(
        states,
        vec![
            SessionState::Idle,
            SessionState::Busy,
            SessionState::Idle,
            SessionState::Busy,
            SessionState::NeedsAttention,
            SessionState::Idle,
        ]
    );
    assert_eq!(changes[4].source, StateSource::Hook);
    assert_eq!(changes[5].source, StateSource::Screen);
}

#[test]
fn hook_command_quotes_space_and_apostrophe() {
    let tmp = tempfile::tempdir().unwrap();
    let mut spec = spec(tmp.path(), &tmp.path().join("session"));
    spec.octryx_bin = PathBuf::from("/Applications/My Support/octryx'bin");
    let plan = ClaudeAdapter::new().prepare(&spec).unwrap();
    let settings = plan
        .files
        .iter()
        .find(|file| file.path.ends_with("claude-settings.json"))
        .unwrap();
    let value: Value = serde_json::from_str(&settings.contents).unwrap();
    let command = value["hooks"]["SessionStart"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert_eq!(
        command,
        "'/Applications/My Support/octryx'\"'\"'bin' hook claude-code SessionStart"
    );
}

#[test]
fn session_start_source_does_not_drop_a_busy_turn() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = ClaudeAdapter::new().detector(&spec);
    assert_eq!(hook(&mut *detector, "UserPromptSubmit"), SessionState::Busy);
    assert!(
        detector.on_hook(&session_start("compact")).is_none(),
        "compact no meio do turno não muda o estado"
    );
    assert!(
        detector.on_hook(&event("UserPromptSubmit")).is_none(),
        "continua Busy: o segundo prompt igual é deduplicado"
    );
    assert!(detector.on_hook(&session_start("resume-other")).is_none());
    assert_eq!(
        detector.on_hook(&session_start("clear")).unwrap().state,
        SessionState::Idle
    );
    assert!(
        detector.on_hook(&session_start("resume")).is_none(),
        "já Idle: resume não reemite (G6)"
    );

    let mut from_busy = ClaudeAdapter::new().detector(&spec);
    assert_eq!(
        hook(&mut *from_busy, "UserPromptSubmit"),
        SessionState::Busy
    );
    assert_eq!(
        from_busy.on_hook(&session_start("resume")).unwrap().state,
        SessionState::Idle
    );

    let mut from_busy = ClaudeAdapter::new().detector(&spec);
    assert_eq!(
        hook(&mut *from_busy, "UserPromptSubmit"),
        SessionState::Busy
    );
    assert_eq!(
        from_busy.on_hook(&session_start("startup")).unwrap().state,
        SessionState::Idle
    );
}

#[test]
fn idle_notification_keeps_idle_and_permission_notification_asks() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/claude-code/notification-idle.jsonl");
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = ClaudeAdapter::new().detector(&spec);
    let changes = replay_path(&mut *detector, &path).unwrap();
    let states: Vec<_> = changes.iter().map(|change| change.state).collect();
    assert_eq!(
        states,
        vec![SessionState::Idle, SessionState::Busy, SessionState::Idle,]
    );

    let mut fresh = ClaudeAdapter::new().detector(&spec);
    assert_eq!(hook(&mut *fresh, "Stop"), SessionState::Idle);
    assert!(
        fresh
            .on_hook(&notification(
                "idle_prompt",
                "Claude is waiting for your input"
            ))
            .is_none()
    );
    let attention = fresh
        .on_hook(&notification(
            "permission_prompt",
            "Claude needs your permission to use Bash",
        ))
        .unwrap();
    assert_eq!(attention.state, SessionState::NeedsAttention);
    assert_eq!(hook(&mut *fresh, "Stop"), SessionState::Idle);
    assert!(
        fresh
            .on_hook(&notification("auth_success", "Logged in"))
            .is_none()
    );
    assert_eq!(hook(&mut *fresh, "UserPromptSubmit"), SessionState::Busy);
}

fn session_start(source: &str) -> HookEvent {
    let mut event = event("SessionStart");
    event.payload["source"] = Value::String(source.into());
    event
}

fn notification(notification_type: &str, message: &str) -> HookEvent {
    let mut event = event("Notification");
    event.payload["notification_type"] = Value::String(notification_type.into());
    event.payload["message"] = Value::String(message.into());
    event
}

fn hook(detector: &mut dyn StateDetector, name: &str) -> SessionState {
    hook_change(detector, name).state
}

fn hook_change(detector: &mut dyn StateDetector, name: &str) -> octryx_core::StateChange {
    detector.on_hook(&event(name)).expect(name)
}

fn event(name: &str) -> HookEvent {
    let mut payload = serde_json::json!({
        "session_id": "session-1",
        "cwd": "/work",
        "transcript_path": "/work/transcript.jsonl",
        "hook_event_name": name,
        "tool_name": "Bash"
    });
    if name == "SessionStart" {
        payload["source"] = Value::String("startup".into());
    }
    HookEvent {
        harness: "claude-code".into(),
        name: name.into(),
        native_session_id: Some("session-1".into()),
        payload,
    }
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
fn hook_output_blocks_pretool_deny_and_ask() {
    let adapter = ClaudeAdapter::new();
    let allow = adapter.hook_output("PreToolUse", Some(&decision(HookAction::Allow, "ok")));
    assert_eq!(allow.exit_code, 0);
    assert!(allow.stderr.is_empty());
    let deny = adapter.hook_output(
        "PreToolUse",
        Some(&decision(HookAction::Deny, "git push bloqueado")),
    );
    assert_eq!(deny.exit_code, 2);
    assert_eq!(deny.stderr, "git push bloqueado");
    let ask = adapter.hook_output(
        "PreToolUse",
        Some(&decision(HookAction::Ask, "requer aprovação humana")),
    );
    assert_eq!(ask.exit_code, 2);
    assert_eq!(ask.stderr, "requer aprovação humana");
    let other = adapter.hook_output("Stop", Some(&decision(HookAction::Deny, "x")));
    assert_eq!(other.exit_code, 0);
    let stop_failure = adapter.hook_output("StopFailure", Some(&decision(HookAction::Deny, "x")));
    assert_eq!(stop_failure.exit_code, 0);
    assert!(stop_failure.stdout.is_empty());
    assert!(stop_failure.stderr.is_empty());
}

#[test]
fn stop_failure_moves_session_to_idle() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = ClaudeAdapter::new().detector(&spec);
    assert_eq!(hook(&mut *detector, "SessionStart"), SessionState::Idle);
    assert_eq!(hook(&mut *detector, "UserPromptSubmit"), SessionState::Busy);

    let mut failed = event("StopFailure");
    failed.payload["error"] = Value::String("rate_limit".into());
    failed.payload["last_assistant_message"] = Value::String("limite atingido".into());
    let change = detector
        .on_hook(&failed)
        .expect("StopFailure leva para Idle");
    assert_eq!(change.state, SessionState::Idle);
    assert_eq!(change.source, StateSource::Hook);
    assert!(change.detail.contains("StopFailure"), "{}", change.detail);
    assert!(change.detail.contains("rate_limit"), "{}", change.detail);

    // Já em Idle: deduplicado.
    assert!(detector.on_hook(&failed).is_none());

    // Payload sem campos opcionais nem `error`: ainda volta para Idle com `unknown`.
    assert_eq!(hook(&mut *detector, "UserPromptSubmit"), SessionState::Busy);
    let bare = detector
        .on_hook(&event("StopFailure"))
        .expect("StopFailure sem campos opcionais leva para Idle");
    assert_eq!(bare.state, SessionState::Idle);
    assert!(bare.detail.contains("unknown"), "{}", bare.detail);

    // Após saída do processo, não muda mais estado.
    let _ = detector.on_exit(Some(1));
    assert!(detector.on_hook(&failed).is_none());
}

#[test]
fn trust_on_temp_copy_preserves_other_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = spec(tmp.path(), &tmp.path().join("session"));
    let adapter = ClaudeAdapter::new();
    let entries = adapter.trust_entries(&spec);
    assert!(
        entries
            .iter()
            .any(|entry| entry.key == tmp.path().display().to_string())
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry.config_file.ends_with(".claude.json"))
    );

    let copy = tmp.path().join("claude.json");
    fs::write(
        &copy,
        serde_json::to_string_pretty(&serde_json::json!({
            "keep": true,
            "projects": {
                "/tmp/example/wt": {
                    "hasTrustDialogAccepted": true,
                    "allowedTools": ["Read"]
                }
            }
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
    assert_eq!(root["keep"], true);
    assert_eq!(
        root["projects"]["/tmp/example/wt"]["allowedTools"][0],
        "Read"
    );
}

#[test]
fn role_briefing_goes_to_append_system_prompt_unless_profile_sets_one() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    let adapter = ClaudeAdapter::new();

    let mut lead = spec(&workdir, &tmp.path().join("s-lead"));
    lead.role = SessionRole::Lead;
    let plan = adapter.prepare(&lead).unwrap();
    let at = plan
        .args
        .iter()
        .position(|a| a == "--append-system-prompt")
        .expect("lead recebe a orientação de papel");
    assert!(plan.args[at + 1].contains("LEAD"));
    assert!(plan.args[at + 1].contains("wait_for_events"));

    let worker = spec(&workdir, &tmp.path().join("s-worker"));
    let plan = adapter.prepare(&worker).unwrap();
    let at = plan
        .args
        .iter()
        .position(|a| a == "--append-system-prompt")
        .unwrap();
    assert!(plan.args[at + 1].contains("WORKER"));

    let mut own = spec(&workdir, &tmp.path().join("s-own"));
    own.role = SessionRole::Lead;
    own.extra_args = vec!["--append-system-prompt=meu".into()];
    let plan = adapter.prepare(&own).unwrap();
    assert!(!plan.args.iter().any(|a| a == "--append-system-prompt"));
}

fn claude_command_line(extra: &[&str]) -> Vec<String> {
    let tmp = tempfile::tempdir().unwrap();
    let mut spec = spec(tmp.path(), &tmp.path().join("session"));
    spec.extra_args = extra.iter().map(ToString::to_string).collect();
    ClaudeAdapter::new().prepare(&spec).unwrap().args
}

/// O Claude Code recusa `--session-id` junto de `--resume` ou `--continue`: vale a linha de
/// comando final, com `resume_args` nos `extra_args` como o daemon faz na retomada.
#[test]
fn resumed_command_line_has_only_the_resume_flag() {
    for role in [SessionRole::Lead, SessionRole::Worker] {
        let tmp = tempfile::tempdir().unwrap();
        let mut spec = spec(tmp.path(), &tmp.path().join("session"));
        spec.role = role;
        let adapter = ClaudeAdapter::new();
        spec.extra_args = adapter.resume_args("session-1").unwrap();
        let args = adapter.prepare(&spec).unwrap().args;
        assert!(!args.iter().any(|a| a == "--session-id"), "{args:?}");
        assert!(!args.iter().any(|a| a == "--fork-session"), "{args:?}");
        assert_eq!(args.iter().filter(|a| *a == "--resume").count(), 1);
        assert_eq!(&args[args.len() - 2..], ["--resume", "session-1"]);
    }
}

#[test]
fn user_resume_and_continue_flags_drop_session_id() {
    for extra in [
        &["--resume", "abc"][..],
        &["--resume=abc"],
        &["--resume"],
        &["-r", "abc"],
        &["-rabc"],
        &["--continue"],
        &["-c"],
        &["--model", "opus", "-c"],
    ] {
        let args = claude_command_line(extra);
        assert!(
            !args.iter().any(|a| a == "--session-id"),
            "{extra:?}: {args:?}"
        );
        assert!(args.ends_with(&extra.iter().map(ToString::to_string).collect::<Vec<_>>()));
    }
}

#[test]
fn new_or_forked_session_keeps_session_id() {
    for extra in [
        &[][..],
        &["--model", "opus"],
        // Depois de `--` é prompt, não opção.
        &["--", "--resume"],
        // Com `--fork-session` o Claude aceita (e usa) o id informado.
        &["--resume", "abc", "--fork-session"],
    ] {
        let args = claude_command_line(extra);
        assert!(
            args.windows(2).any(|w| w == ["--session-id", "session-1"]),
            "{extra:?}: {args:?}"
        );
    }
}

#[test]
fn settings_open_no_broad_claude_read_and_install_fail_closed_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("meu_repo.x");
    fs::create_dir_all(workdir.join(".git")).unwrap();
    let plan = ClaudeAdapter::new()
        .prepare(&spec(&workdir, &tmp.path().join("session")))
        .unwrap();
    let settings = plan
        .files
        .iter()
        .find(|file| file.path.ends_with("claude-settings.json"))
        .unwrap();
    let settings: Value = serde_json::from_str(&settings.contents).unwrap();

    let deny: Vec<&str> = settings["permissions"]["deny"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    // Deny vence allow: estas duas formas fechariam também a memória e os tool-results.
    assert!(!deny.contains(&"Read(~/.claude/**)"));
    assert!(!deny.contains(&"Read(~/.claude/projects/**)"));
    for rule in [
        "Edit(~/.claude/**)",
        "Read(~/.claude/.*)",
        "Read(~/.claude/*.json)",
        "Read(~/.claude/*.jsonl)",
        "Read(~/.claude/projects/*/*.jsonl)",
        "Read(~/.codex/**)",
        "Read(~/.gemini/**)",
        "Read(~/.cursor/**)",
    ] {
        assert!(deny.contains(&rule), "{rule}");
    }

    let guard = &settings["hooks"]["PreToolUse"][1];
    let tools: Vec<&str> = guard["matcher"].as_str().unwrap().split('|').collect();
    for tool in ["Read", "Grep", "Glob", "Bash"] {
        assert!(tools.contains(&tool), "{tool}");
    }
    assert_eq!(guard["hooks"][0]["onFailure"], "block");
    // O guarda de leitura não ganhou NotebookEdit nem MCP.
    assert_eq!(
        guard["matcher"],
        "Read|Grep|Glob|LSP|NotebookRead|Bash|Monitor"
    );
    let slug: String = fs::canonicalize(&workdir)
        .unwrap()
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    assert_eq!(
        guard["hooks"][0]["command"],
        format!("'/opt/octryx bin' hook claude-code ReadGuard {slug}")
    );
}

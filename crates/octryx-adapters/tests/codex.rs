//! Plano de spawn e detector do Codex.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use octryx_adapters::{
    Adapter, CODEX_TESTED_VERSION, CodexAdapter, FileLocation, HookEvent, SessionSpec,
    StateDetector, TrustEntry, cleanup, materialize, parse_hook, replay_path,
};
use octryx_core::api::{HookAction, HookDecision};
use octryx_core::{
    CodexSandboxMode, OscSequence, ScreenView, SessionId, SessionRole, SessionState, StateSource,
};

fn spec(workdir: &std::path::Path, session_dir: &std::path::Path) -> SessionSpec {
    let mut spec = SessionSpec::new(
        SessionId::new("sess-1").unwrap(),
        SessionRole::Worker,
        workdir,
        session_dir,
        PathBuf::from("/opt/octryx bin"),
        "OCTRYX_SESSION_TOKEN",
    );
    spec.native_session_id = Some("thread-1".into());
    spec.extra_args = vec!["-s".into(), "read-only".into()];
    spec
}

#[test]
fn codex_policy_hook_is_injected_for_lead_and_worker_with_parseable_toml() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = spec(tmp.path(), &tmp.path().join("session"));
    s.extra_args.clear();
    for role in [SessionRole::Lead, SessionRole::Worker] {
        s.role = role;
        let plan = CodexAdapter::new().prepare(&s).unwrap();
        assert!(
            plan.args
                .iter()
                .any(|a| a == "--dangerously-bypass-hook-trust")
        );
        let value = plan
            .args
            .windows(2)
            .find(|w| w[0] == "-c" && w[1].starts_with("hooks.PreToolUse="))
            .unwrap()[1]
            .split_once('=')
            .unwrap()
            .1;
        let parsed: toml::Value = toml::from_str(&format!("hooks.PreToolUse={value}")).unwrap();
        assert_eq!(
            parsed["hooks"]["PreToolUse"][0]["matcher"].as_str(),
            Some("")
        );
        assert_eq!(
            parsed["hooks"]["PreToolUse"][0]["hooks"][0]["type"].as_str(),
            Some("command")
        );
        assert!(
            parsed["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("hook --deadline-secs 130 codex PreToolUse")
        );
        assert!(
            parsed["hooks"]["PreToolUse"][0]["hooks"][0]["timeout"]
                .as_integer()
                .unwrap()
                > 0
        );
    }
}

#[test]
fn project_hooks_disable_injected_hook_and_add_session_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = spec(tmp.path(), &tmp.path().join("session"));
    s.extra_args.clear();
    fs::create_dir_all(tmp.path().join(".codex")).unwrap();
    for (file, contents) in [
        ("hooks.json", "{}"),
        ("config.toml", "[hooks]\n"),
        (
            "config.toml",
            "model = \"x\"\n[[hooks.PreToolUse]]\nmatcher = \"\"\n",
        ),
        ("config.toml", "hooks.PreToolUse = []\n"),
        ("config.toml", "  [ hooks.Stop ]\n"),
    ] {
        let path = tmp.path().join(".codex");
        let json = path.join("hooks.json");
        let toml = path.join("config.toml");
        let _ = fs::remove_file(&json);
        let _ = fs::remove_file(&toml);
        fs::write(path.join(file), contents).unwrap();
        let plan = CodexAdapter::new().prepare(&s).unwrap();
        assert!(
            !plan
                .args
                .iter()
                .any(|a| a == "--dangerously-bypass-hook-trust")
        );
        assert!(!plan.args.iter().any(|a| a.contains("hooks.PreToolUse=")));
        assert!(plan.warnings.iter().any(|w| {
            w.contains("hooks de projeto do Codex presentes: [policy] não aplicado nesta sessão")
        }));
    }
}

#[test]
fn config_toml_without_hooks_keeps_the_injected_policy_hook() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = spec(tmp.path(), &tmp.path().join("session"));
    s.extra_args.clear();
    fs::create_dir_all(tmp.path().join(".codex")).unwrap();
    fs::write(
        tmp.path().join(".codex/config.toml"),
        "hooks_note = \"nada\"\n[profiles.x]\nmodel = \"y\"\n",
    )
    .unwrap();
    let plan = CodexAdapter::new().prepare(&s).unwrap();
    assert!(plan.args.iter().any(|a| a.contains("hooks.PreToolUse=")));
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
}

#[test]
fn extra_args_hook_configuration_or_trust_flag_is_not_duplicated() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = spec(tmp.path(), &tmp.path().join("session"));
    s.extra_args = vec!["--dangerously-bypass-hook-trust".into()];
    let plan = CodexAdapter::new().prepare(&s).unwrap();
    assert_eq!(
        plan.args
            .iter()
            .filter(|a| a.as_str() == "--dangerously-bypass-hook-trust")
            .count(),
        1
    );
    assert_eq!(
        plan.args
            .iter()
            .filter(|a| a.contains("hooks.PreToolUse="))
            .count(),
        1
    );
    s.extra_args = vec!["-c".into(), "hooks.PreToolUse=[]".into()];
    let plan = CodexAdapter::new().prepare(&s).unwrap();
    assert!(
        !plan
            .args
            .iter()
            .any(|a| a == "--dangerously-bypass-hook-trust")
    );
    assert_eq!(
        plan.args
            .iter()
            .filter(|a| a.contains("hooks.PreToolUse="))
            .count(),
        1
    );
}

#[test]
fn reviewer_and_hook_output_follow_codex_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = spec(tmp.path(), &tmp.path().join("session"));
    s.role = SessionRole::Reviewer;
    s.extra_args.clear();
    let plan = CodexAdapter::new()
        .oneshot_plan(&s, "review", "{}")
        .unwrap();
    assert!(
        !plan
            .args
            .iter()
            .any(|a| a == "--dangerously-bypass-hook-trust" || a.contains("hooks.PreToolUse="))
    );
    let deny = HookDecision {
        action: HookAction::Deny,
        reason: "motivo teste".into(),
        rule: None,
    };
    let out = CodexAdapter::new().hook_output("PreToolUse", Some(&deny));
    assert_eq!(out.exit_code, 2);
    assert_eq!(out.stderr, "motivo teste");
    let allow = HookDecision {
        action: HookAction::Allow,
        reason: String::new(),
        rule: None,
    };
    assert_eq!(
        CodexAdapter::new()
            .hook_output("PreToolUse", Some(&allow))
            .exit_code,
        0
    );
}

#[test]
fn parses_codex_pretooluse_payload_and_extracts_shell_command() {
    let event = parse_hook("codex", "PreToolUse", br#"{"session_id":"s","turn_id":"t","cwd":"/repo","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"git push origin main"},"tool_use_id":"u"}"#).unwrap();
    assert_eq!(event.name, "PreToolUse");
    assert_eq!(event.payload["tool_name"], "Bash");
    assert_eq!(
        event.payload["tool_input"]["command"],
        "git push origin main"
    );
}

fn config<'a>(args: &'a [String], prefix: &str) -> &'a str {
    args.windows(2)
        .find(|pair| pair[0] == "-c" && pair[1].starts_with(prefix))
        .unwrap()[1]
        .as_str()
}

#[test]
fn spawn_plan_sets_env_vars_and_skill_in_the_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(&workdir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    fs::write(workdir.join("keep.txt"), "user\n").unwrap();
    let session_dir = tmp.path().join("session");
    let spec = spec(&workdir, &session_dir);
    let adapter = CodexAdapter::new();
    assert_eq!(adapter.id(), "codex");
    assert_eq!(adapter.version_args(), &["--version"]);
    assert!(adapter.check_version("codex-cli 0.179.0").warning.is_none());
    assert_eq!(
        adapter.check_version("codex-cli 0.179.0").tested_version,
        CODEX_TESTED_VERSION
    );

    let plan = adapter.prepare(&spec).unwrap();
    assert!(
        plan.warnings
            .iter()
            .all(|w| !w.contains("fica vazio no plano"))
    );
    assert_eq!(plan.program, "codex");
    assert_eq!(
        config(&plan.args, "mcp_servers.octryx.command="),
        "mcp_servers.octryx.command=\"/opt/octryx bin\""
    );
    assert_eq!(
        config(&plan.args, "mcp_servers.octryx.args="),
        "mcp_servers.octryx.args=[\"mcp\"]"
    );
    assert_eq!(
        config(&plan.args, "mcp_servers.octryx.env_vars="),
        "mcp_servers.octryx.env_vars=[\"OCTRYX_SESSION_TOKEN\", \"OCTRYX_DATA_DIR\"]"
    );
    assert_eq!(
        config(&plan.args, "mcp_servers.octryx.tool_timeout_sec="),
        "mcp_servers.octryx.tool_timeout_sec=300"
    );
    assert_eq!(
        config(&plan.args, "notify="),
        "notify=[\"/opt/octryx bin\", \"hook\", \"codex\", \"notify\"]"
    );
    assert_eq!(
        config(&plan.args, "check_for_update_on_startup="),
        "check_for_update_on_startup=false"
    );
    assert!(
        plan.args
            .windows(2)
            .any(|pair| pair[0] == "-s" && pair[1] == "workspace-write")
    );
    assert_eq!(plan.args[plan.args.len() - 2..], ["-s", "read-only"]);
    assert_eq!(
        plan.env.get("OCTRYX_SESSION_TOKEN").map(String::as_str),
        Some("")
    );
    assert_eq!(
        plan.env.get("SHELL").map(String::as_str),
        Some(octryx_adapters::explicit_shell().as_str())
    );
    assert_eq!(plan.env.len(), 2);
    assert_eq!(
        plan.git_exclude,
        vec![
            ".agents/skills/octryx-start/".to_string(),
            ".agents/skills/octryx-dispatch/".to_string(),
            ".agents/skills/octryx-ask/".to_string(),
            ".agents/skills/octryx-status/".to_string(),
            ".agents/skills/octryx-pause/".to_string(),
            ".agents/skills/octryx-end/".to_string(),
        ]
    );
    assert!(
        plan.files
            .iter()
            .all(|file| file.location == FileLocation::Workdir)
    );

    materialize(&plan, &spec).unwrap();
    for slug in ["start", "dispatch", "ask", "status", "pause", "end"] {
        let skill =
            fs::read_to_string(workdir.join(format!(".agents/skills/octryx-{slug}/SKILL.md")))
                .unwrap();
        assert!(skill.contains("# _octryx: sess-1"), "{slug}");
    }
    let start = fs::read_to_string(workdir.join(".agents/skills/octryx-start/SKILL.md")).unwrap();
    assert!(start.contains("get_playbook"));
    let dispatch =
        fs::read_to_string(workdir.join(".agents/skills/octryx-dispatch/SKILL.md")).unwrap();
    assert!(dispatch.contains("create_task"));
    let pause = fs::read_to_string(workdir.join(".agents/skills/octryx-pause/SKILL.md")).unwrap();
    assert!(pause.contains("pause_run"));
    let end = fs::read_to_string(workdir.join(".agents/skills/octryx-end/SKILL.md")).unwrap();
    assert!(end.contains("end_run"));
    assert!(!workdir.join(".agents/skills/octryx-ping/SKILL.md").exists());
    assert!(workdir.join("keep.txt").is_file());
    let exclude = fs::read_to_string(workdir.join(".git/info/exclude")).unwrap();
    assert!(exclude.contains(".agents/skills/octryx-dispatch/"));
    assert!(!session_dir.exists());

    cleanup(&plan, &spec).unwrap();
    assert!(
        !workdir
            .join(".agents/skills/octryx-dispatch/SKILL.md")
            .exists()
    );
    assert!(workdir.join("keep.txt").is_file());
    let exclude = fs::read_to_string(workdir.join(".git/info/exclude")).unwrap_or_default();
    assert!(!exclude.contains("octryx"));
}

#[test]
fn mcp_tools_are_preapproved_for_lead_and_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let expected = "mcp_servers.octryx.default_tools_approval_mode=\"approve\"";
    let lead_plan = CodexAdapter::new()
        .prepare(&lead_spec(&repo, &tmp.path().join("lead")))
        .unwrap();
    assert!(lead_plan.args.iter().any(|arg| arg == expected));

    let worker_spec = spec(&repo, &tmp.path().join("worker"));
    let worker_plan = CodexAdapter::new().prepare(&worker_spec).unwrap();
    assert!(worker_plan.args.iter().any(|arg| arg == expected));
}

#[test]
fn explicit_mcp_approval_override_is_not_duplicated() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let key = "mcp_servers.octryx.default_tools_approval_mode";
    let cases: [&[&str]; 3] = [
        &[
            "-c",
            "mcp_servers.octryx.default_tools_approval_mode = \"prompt\"",
        ],
        &[
            "--config",
            "mcp_servers.octryx.default_tools_approval_mode=\"prompt\"",
        ],
        &["--config=mcp_servers.octryx.default_tools_approval_mode = \"prompt\""],
    ];
    for extra in cases {
        let mut spec = lead_spec(&repo, &tmp.path().join("session"));
        spec.extra_args = extra.iter().map(|arg| (*arg).to_string()).collect();
        let plan = CodexAdapter::new().prepare(&spec).unwrap();
        let overrides: Vec<_> = plan.args.iter().filter(|arg| arg.contains(key)).collect();
        assert_eq!(overrides.len(), 1, "{extra:?}: {:?}", plan.args);
        assert!(
            overrides[0].contains("prompt"),
            "{extra:?}: {:?}",
            plan.args
        );
    }
}

#[test]
fn other_mcp_octryx_keys_do_not_disable_preapproval() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let mut spec = lead_spec(&repo, &tmp.path().join("session"));
    spec.extra_args = ["-c", "mcp_servers.octryx.tool_timeout_sec=10"]
        .map(str::to_string)
        .to_vec();
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert!(
        plan.args
            .iter()
            .any(|arg| { arg == "mcp_servers.octryx.default_tools_approval_mode=\"approve\"" })
    );
}

#[test]
fn toml_override_escapes_quotes_in_the_binary_path() {
    let tmp = tempfile::tempdir().unwrap();
    let mut spec = spec(tmp.path(), &tmp.path().join("session"));
    spec.octryx_bin = PathBuf::from("/opt/octryx\"bin");
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert_eq!(
        config(&plan.args, "mcp_servers.octryx.command="),
        "mcp_servers.octryx.command=\"/opt/octryx\\\"bin\""
    );
    assert!(config(&plan.args, "notify=").contains(r#""/opt/octryx\"bin""#));
}

fn git(dir: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn managed_worktree_adds_git_common_dir_as_writable_root() {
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
    let mut spec = spec(&wt, &tmp.path().join("session"));
    spec.managed_worktree = true;
    spec.extra_args.clear();
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    let roots = config(&plan.args, "sandbox_workspace_write.writable_roots=");
    let common = repo.join(".git");
    let logical = common.display().to_string();
    let resolved = fs::canonicalize(&common)
        .unwrap_or(common)
        .display()
        .to_string();
    assert!(
        roots.contains(&logical) || roots.contains(&resolved),
        "writable_roots deveria incluir o git-common-dir: {roots}"
    );
    assert!(
        roots.contains("worktrees"),
        "writable_roots deveria incluir o git-dir da worktree: {roots}"
    );
    assert!(
        plan.args
            .windows(2)
            .any(|pair| pair[0] == "-s" && pair[1] == "workspace-write")
    );
}

#[test]
fn writable_roots_absent_without_managed_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    git(&workdir, &["init", "--quiet", "-b", "main"]);
    let spec = spec(&workdir, &tmp.path().join("session"));
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert!(
        plan.args.iter().all(|arg| !arg.contains("writable_roots")),
        "{:?}",
        plan.args
    );
}

fn lead_spec(repo: &std::path::Path, session_dir: &std::path::Path) -> SessionSpec {
    let mut spec = spec(repo, session_dir);
    spec.role = SessionRole::Lead;
    spec.extra_args.clear();
    spec
}

fn init_repo(tmp: &std::path::Path) -> PathBuf {
    let repo = tmp.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--quiet", "-b", "main"]);
    repo
}

fn sandbox_values(args: &[String]) -> Vec<&str> {
    args.windows(2)
        .filter(|pair| pair[0] == "-s")
        .map(|pair| pair[1].as_str())
        .collect()
}

#[test]
fn lead_defaults_to_workspace_write_with_the_git_dir_writable() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let spec = lead_spec(&repo, &tmp.path().join("session"));
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert_eq!(sandbox_values(&plan.args), ["workspace-write"]);
    let roots = config(&plan.args, "sandbox_workspace_write.writable_roots=");
    let git_dir = repo.join(".git");
    assert!(
        roots.contains(&git_dir.display().to_string())
            || roots.contains(&fs::canonicalize(&git_dir).unwrap().display().to_string()),
        "writable_roots deveria incluir o diretório git: {roots}"
    );
}

#[test]
fn lead_read_only_has_no_writable_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let mut spec = lead_spec(&repo, &tmp.path().join("session"));
    spec.codex_lead_sandbox = CodexSandboxMode::ReadOnly;
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert_eq!(sandbox_values(&plan.args), ["read-only"]);
    assert!(plan.args.iter().all(|arg| !arg.contains("writable_roots")));
}

#[test]
fn lead_none_adds_no_sandbox_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let mut spec = lead_spec(&repo, &tmp.path().join("session"));
    spec.codex_lead_sandbox = CodexSandboxMode::None;
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert!(sandbox_values(&plan.args).is_empty(), "{:?}", plan.args);
    assert!(plan.args.iter().all(|arg| !arg.contains("writable_roots")));
}

#[test]
fn lead_never_overrides_an_explicit_sandbox_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let cases: [&[&str]; 10] = [
        &["-s", "danger-full-access"],
        &["--sandbox", "read-only"],
        &["--sandbox=read-only"],
        &["-sread-only"],
        &["--full-auto"],
        &["--dangerously-bypass-approvals-and-sandbox"],
        &["-c", "sandbox_mode=read-only"],
        &["--config", "sandbox_mode=read-only"],
        &["--config=sandbox_mode=read-only"],
        &["--config", "sandbox_mode = none"],
    ];
    for extra in cases {
        let mut spec = lead_spec(&repo, &tmp.path().join("session"));
        spec.extra_args = extra.iter().map(|arg| (*arg).to_string()).collect();
        let plan = CodexAdapter::new().prepare(&spec).unwrap();
        let ours = plan
            .args
            .iter()
            .take(plan.args.len() - extra.len())
            .any(|arg| arg == "-s" || arg == "workspace-write");
        assert!(
            !ours,
            "Octryx acrescentou sandbox com {extra:?}: {:?}",
            plan.args
        );
        assert!(
            plan.args.iter().all(|arg| !arg.contains("writable_roots")),
            "{extra:?}: {:?}",
            plan.args
        );
        assert!(plan.args.ends_with(&spec.extra_args));
    }
}

#[test]
fn lead_config_for_another_key_does_not_override_sandbox() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let mut spec = lead_spec(&repo, &tmp.path().join("session"));
    spec.extra_args = ["-c", "model=x"].map(str::to_string).to_vec();
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert_eq!(sandbox_values(&plan.args), ["workspace-write"]);
}

#[test]
fn worker_sandbox_ignores_the_lead_setting() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let mut spec = spec(&repo, &tmp.path().join("session"));
    spec.extra_args.clear();
    spec.codex_lead_sandbox = CodexSandboxMode::None;
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert_eq!(sandbox_values(&plan.args), ["workspace-write"]);
}

#[test]
fn osc_drives_the_turn_and_clear_does_not_exit() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = CodexAdapter::new().detector(&spec);
    assert_eq!(
        osc(&mut *detector, "state=idle:app=codex").state,
        SessionState::Idle
    );
    assert_eq!(
        osc(&mut *detector, "state=working:app=codex").state,
        SessionState::Busy
    );
    assert_eq!(
        osc(&mut *detector, "state=done:app=codex").state,
        SessionState::Idle
    );
    assert_eq!(
        osc(&mut *detector, "state=working:app=codex").state,
        SessionState::Busy
    );
    assert_eq!(
        osc(&mut *detector, "state=blocked:app=codex:kind=permission").state,
        SessionState::NeedsAttention
    );
    assert!(
        detector
            .on_osc(&OscSequence {
                code: 7501,
                data: "state=clear".into()
            })
            .is_none()
    );
    let exited = detector.on_exit(Some(0)).unwrap();
    assert_eq!(exited.state, SessionState::Exited { code: Some(0) });
    assert_eq!(exited.source, StateSource::Process);
    assert!(detector.on_hook(&notify("thread-1", "ok")).is_none());
}

#[test]
fn first_thread_is_main_and_later_subthread_does_not_end_the_turn() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = CodexAdapter::new().detector(&spec);
    assert_eq!(
        osc(&mut *detector, "state=working:app=codex").state,
        SessionState::Busy
    );
    let done = detector.on_hook(&notify("thread-main", "OK")).unwrap();
    assert_eq!(done.state, SessionState::Idle);
    assert_eq!(done.source, StateSource::Hook);
    assert_eq!(
        osc(&mut *detector, "state=working:app=codex").state,
        SessionState::Busy
    );
    assert!(
        detector
            .on_hook(&notify(
                "thread-title",
                "Generate a concise, single-line task title"
            ))
            .is_none()
    );
    assert_eq!(
        osc(&mut *detector, "state=idle:app=codex").state,
        SessionState::Idle
    );
}

#[test]
fn permission_screen_is_fallback_and_other_blocked_is_ignored() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = CodexAdapter::new().detector(&spec);
    assert!(
        detector
            .on_osc(&OscSequence {
                code: 7501,
                data: "state=blocked:app=codex:kind=network".into(),
            })
            .is_none()
    );
    let attention = detector
        .on_screen(&Lines(
            "Would you like to run the following command?\nPress enter to confirm or esc to cancel",
        ))
        .unwrap();
    assert_eq!(attention.state, SessionState::NeedsAttention);
    assert_eq!(attention.source, StateSource::Screen);
    assert!(
        detector
            .on_screen(&Lines("Ask Codex to do anything"))
            .is_none()
    );
}

#[test]
fn hook_failure_screen_signals_do_not_change_session_state() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = CodexAdapter::new().detector(&spec);
    let screen = Lines(
        "• Blocked by hook\n  └ error: unrecognized subcommand 'codex'\n      tip: a similar subcommand exists: 'claude'\n• Hook failed\n  └ hook exited with code 127",
    );

    assert!(detector.on_screen(&screen).is_none());
    let signals = detector.on_screen_signals(&screen);
    assert_eq!(signals.len(), 2);
    assert_eq!(signals[0].kind, "blocked");
    assert_eq!(signals[0].detail, "error: unrecognized subcommand 'codex'");
    assert_eq!(signals[1].kind, "failed");
    assert_eq!(signals[1].detail, "hook exited with code 127");
    assert!(detector.on_screen(&screen).is_none());
    assert!(detector.on_screen_signals(&screen).is_empty());
}

#[test]
fn hook_failure_screen_deduplicates_text_and_resets_after_busy() {
    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = CodexAdapter::new().detector(&spec);
    assert_eq!(
        osc(&mut *detector, "state=working:app=codex").state,
        SessionState::Busy
    );
    let first = Lines("• Hook failed\n  └ hook exited with code 127");
    assert_eq!(detector.on_screen_signals(&first).len(), 1);
    assert!(detector.on_screen_signals(&first).is_empty());

    assert!(
        detector
            .on_osc(&OscSequence {
                code: 7501,
                data: "state=working:app=codex".into(),
            })
            .is_none()
    );
    let new_block = Lines("• Blocked by hook\n  └ error: unknown command in hook");
    assert!(
        detector
            .on_osc(&OscSequence {
                code: 7501,
                data: "state=working:app=codex".into(),
            })
            .is_none()
    );
    assert!(detector.on_screen_signals(&new_block).is_empty());
    assert_eq!(
        osc(&mut *detector, "state=idle:app=codex").state,
        SessionState::Idle
    );
    assert_eq!(
        osc(&mut *detector, "state=working:app=codex").state,
        SessionState::Busy
    );
    let signals = detector.on_screen_signals(&new_block);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].kind, "blocked");
    assert_eq!(signals[0].detail, "error: unknown command in hook");
    assert!(detector.on_screen_signals(&first).is_empty());
}

#[test]
fn real_session_fixture_replays_idle_busy_attention_and_exit() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/codex/session.jsonl");
    let text = fs::read_to_string(&path).unwrap();
    let mut threads = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(trimmed).unwrap();
        if value["kind"] != "hook" {
            continue;
        }
        let stdin = serde_json::to_vec(&value["data"]["payload"]).unwrap();
        let event = parse_hook("codex", "notify", &stdin).unwrap();
        assert_eq!(event.harness, "codex");
        assert_eq!(event.name, "notify");
        threads.push(event.native_session_id.unwrap());
    }
    assert_eq!(
        threads,
        vec!["thread-main".to_string(), "thread-title".to_string()]
    );

    let spec = spec(std::path::Path::new("/tmp"), std::path::Path::new("/tmp"));
    let mut detector = CodexAdapter::new().detector(&spec);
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
            SessionState::Busy,
            SessionState::Idle,
            SessionState::Exited { code: Some(0) },
        ]
    );
    assert_eq!(changes[0].source, StateSource::Osc);
    assert_eq!(changes[2].source, StateSource::Osc);
    assert_eq!(changes[4].source, StateSource::Osc);
    assert_eq!(changes[7].source, StateSource::Process);
}

fn osc(detector: &mut dyn StateDetector, data: &str) -> octryx_core::StateChange {
    detector
        .on_osc(&OscSequence {
            code: 7501,
            data: data.into(),
        })
        .unwrap()
}

fn notify(thread: &str, message: &str) -> HookEvent {
    HookEvent {
        harness: "codex".into(),
        name: "notify".into(),
        native_session_id: Some(thread.into()),
        payload: serde_json::json!({
            "type": "agent-turn-complete",
            "thread-id": thread,
            "turn-id": "turn-1",
            "cwd": "/work",
            "client": "codex-tui",
            "input-messages": [message],
            "last-assistant-message": message
        }),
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

#[test]
fn trust_on_temp_toml_preserves_other_sections() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = spec(tmp.path(), &tmp.path().join("session"));
    let adapter = CodexAdapter::new();
    assert!(
        adapter
            .trust_entries(&spec)
            .iter()
            .all(|entry| entry.config_file.ends_with("config.toml"))
    );
    let copy = tmp.path().join("config.toml");
    fs::write(
        &copy,
        "keep = true\n\n[projects.\"/tmp/example/wt\"]\ntrust_level = \"trusted\"\n\n[projects.\"/tmp/example/keep\"]\ntrust_level = \"trusted\"\n",
    )
    .unwrap();
    let gone = TrustEntry {
        config_file: copy.clone(),
        key: "/tmp/example/wt".into(),
    };
    let stay = TrustEntry {
        config_file: copy.clone(),
        key: "/tmp/example/keep".into(),
    };
    assert!(adapter.trust_entry_exists(&gone).unwrap());
    adapter.forget_trust(&gone).unwrap();
    assert!(!adapter.trust_entry_exists(&gone).unwrap());
    assert!(adapter.trust_entry_exists(&stay).unwrap());
    let text = fs::read_to_string(&copy).unwrap();
    assert!(text.contains("keep = true"));
    assert!(!text.contains("/tmp/example/wt"));
}

#[test]
fn os_sandbox_replaces_codex_workspace_write_and_drops_its_writable_roots() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    let mut spec = spec(&workdir, &tmp.path().join("session"));
    spec.extra_args.clear();
    spec.managed_worktree = true;
    let mut plan = CodexAdapter.prepare(&spec).unwrap();
    let pos = plan.args.iter().position(|a| a == "-s").unwrap();
    assert_eq!(plan.args[pos + 1], "workspace-write");
    plan.args.extend([
        "-c".to_string(),
        "sandbox_workspace_write.writable_roots=[\"/example/.git\"]".to_string(),
    ]);
    let before = plan.args.len();
    CodexAdapter.adapt_plan_for_os_sandbox(&mut plan);
    let pos = plan.args.iter().position(|a| a == "-s").unwrap();
    assert_eq!(plan.args[pos + 1], "danger-full-access");
    assert!(!plan.args.iter().any(|a| a == "workspace-write"));
    assert!(
        !plan
            .args
            .iter()
            .any(|a| a.starts_with("sandbox_workspace_write."))
    );
    assert_eq!(plan.args.len(), before);
    assert!(
        plan.args
            .windows(2)
            .any(|a| a == ["--ask-for-approval", "never"])
    );
    assert!(
        plan.args
            .iter()
            .any(|a| a == "check_for_update_on_startup=false")
    );
}

#[test]
fn os_sandbox_respects_all_explicit_approval_flags() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    for extra in [
        vec!["-a", "on-request"],
        vec!["--ask-for-approval", "on-request"],
        vec!["-c", "approval_policy=on-request"],
    ] {
        let mut sp = spec(&workdir, &tmp.path().join("session"));
        sp.extra_args = extra.iter().map(|s| s.to_string()).collect();
        let mut plan = CodexAdapter.prepare(&sp).unwrap();
        CodexAdapter.adapt_plan_for_os_sandbox(&mut plan);
        assert!(
            !plan
                .args
                .windows(2)
                .any(|a| a == ["--ask-for-approval", "never"]),
            "{:?}",
            plan.args
        );
    }
}

#[test]
fn ordinary_codex_plan_does_not_add_approval_flag() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    let plan = CodexAdapter
        .prepare(&spec(&workdir, &tmp.path().join("session")))
        .unwrap();
    assert!(!plan.args.iter().any(|a| a == "--ask-for-approval"));
    let skills: Vec<_> = plan
        .files
        .iter()
        .filter(|f| f.path.to_string_lossy().ends_with("SKILL.md"))
        .collect();
    assert!(!skills.is_empty());
    assert!(skills.iter().all(|f| !f.contents.contains("octryx_octryx")));
}

#[test]
fn role_briefing_goes_to_developer_instructions_unless_profile_sets_them() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let adapter = CodexAdapter::new();
    let plan = adapter
        .prepare(&lead_spec(&repo, &tmp.path().join("s1")))
        .unwrap();
    let briefing = plan
        .args
        .iter()
        .find(|a| a.starts_with("developer_instructions="))
        .expect("lead recebe a orientação de papel");
    let value: toml::Value =
        toml::from_str(briefing).expect("developer_instructions é TOML válido");
    let text = value["developer_instructions"].as_str().unwrap();
    assert!(text.contains("LEAD") && text.contains('\n'));

    let mut own = lead_spec(&repo, &tmp.path().join("s2"));
    own.extra_args = vec!["-c".into(), "developer_instructions=\"meu\"".into()];
    let plan = adapter.prepare(&own).unwrap();
    assert_eq!(
        plan.args
            .iter()
            .filter(|a| a.starts_with("developer_instructions="))
            .count(),
        1
    );
}

#[test]
fn codex_lead_sandbox_matrix_and_os_adaptation() {
    use octryx_adapters::codex_lead_uses_octryx_sandbox;

    let cases: &[(CodexSandboxMode, &[&str], bool)] = &[
        (CodexSandboxMode::WorkspaceWrite, &[], false),
        (CodexSandboxMode::ReadOnly, &[], false),
        (CodexSandboxMode::None, &[], true),
        (CodexSandboxMode::None, &["-s", "read-only"], false),
        (CodexSandboxMode::None, &["-s=read-only"], false),
        (CodexSandboxMode::None, &["--sandbox=read-only"], false),
        (CodexSandboxMode::None, &["-s", "workspace-write"], false),
        (CodexSandboxMode::None, &["-s=workspace-write"], false),
        (
            CodexSandboxMode::None,
            &["--sandbox=workspace-write"],
            false,
        ),
        (CodexSandboxMode::None, &["--full-auto"], false),
        (
            CodexSandboxMode::None,
            &["-c", "sandbox_mode=read-only"],
            false,
        ),
        (
            CodexSandboxMode::None,
            &["-c", "sandbox_mode=workspace-write"],
            false,
        ),
        (CodexSandboxMode::WorkspaceWrite, &["--yolo"], true),
        (CodexSandboxMode::ReadOnly, &["--yolo"], true),
        (
            CodexSandboxMode::WorkspaceWrite,
            &["--dangerously-bypass-approvals-and-sandbox"],
            true,
        ),
        (
            CodexSandboxMode::WorkspaceWrite,
            &["-s", "danger-full-access"],
            true,
        ),
        (CodexSandboxMode::ReadOnly, &["-s=danger-full-access"], true),
        (
            CodexSandboxMode::WorkspaceWrite,
            &["--sandbox=danger-full-access"],
            true,
        ),
        (
            CodexSandboxMode::WorkspaceWrite,
            &["-c", "sandbox_mode=danger-full-access"],
            true,
        ),
    ];

    for (mode, extra, expected_octryx) in cases {
        let extra_vec: Vec<String> = extra.iter().map(|s| (*s).to_string()).collect();
        let res = codex_lead_uses_octryx_sandbox(*mode, &extra_vec);
        assert_eq!(
            res.is_ok(),
            *expected_octryx,
            "mode={mode:?} extra={extra:?} got={res:?}"
        );
    }

    // Com codex_lead_sandbox = "none", adapt_plan_for_os_sandbox deve acrescentar danger-full-access.
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let mut sp = lead_spec(&repo, &tmp.path().join("s-none"));
    sp.codex_lead_sandbox = CodexSandboxMode::None;
    let mut plan = CodexAdapter::new().prepare(&sp).unwrap();
    assert!(sandbox_values(&plan.args).is_empty());
    CodexAdapter.adapt_plan_for_os_sandbox(&mut plan);
    assert_eq!(sandbox_values(&plan.args), ["danger-full-access"]);

    // Com --yolo, prepare não acrescenta -s e adapt_plan_for_os_sandbox não duplica -s nem -a.
    let mut yolo_sp = lead_spec(&repo, &tmp.path().join("s-yolo"));
    yolo_sp.extra_args = vec!["--yolo".to_string()];
    let mut yolo_plan = CodexAdapter::new().prepare(&yolo_sp).unwrap();
    assert!(sandbox_values(&yolo_plan.args).is_empty());
    CodexAdapter.adapt_plan_for_os_sandbox(&mut yolo_plan);
    assert!(sandbox_values(&yolo_plan.args).is_empty());
    assert!(!yolo_plan.args.iter().any(|a| a == "--ask-for-approval"));
}

#[test]
fn lead_in_nonrepo_parent_with_nested_repos_leaves_git_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let parent = tmp.path().join("parent");
    let children = [parent.join("a"), parent.join("b")];
    for child in &children {
        fs::create_dir_all(child).unwrap();
        git(child, &["init", "--quiet", "-b", "main"]);
    }
    let before: Vec<Option<String>> = children
        .iter()
        .map(|c| fs::read_to_string(c.join(".git/info/exclude")).ok())
        .collect();
    let session_dir = tmp.path().join("session");
    let mut spec = spec(&parent, &session_dir);
    spec.role = SessionRole::Lead;
    let plan = CodexAdapter::new().prepare(&spec).unwrap();

    materialize(&plan, &spec).unwrap();
    assert!(
        parent
            .join(".agents/skills/octryx-start/SKILL.md")
            .is_file()
    );
    assert!(!parent.join(".git").exists());
    cleanup(&plan, &spec).unwrap();
    assert!(!parent.join(".agents/skills/octryx-start/SKILL.md").exists());
    assert!(!parent.join(".git").exists());
    for (child, old) in children.iter().zip(before) {
        assert_eq!(
            fs::read_to_string(child.join(".git/info/exclude")).ok(),
            old
        );
    }
}

#[test]
fn malformed_local_git_still_fails_materialize() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    fs::write(workdir.join(".git"), "not a gitdir pointer\n").unwrap();
    let mut spec = spec(&workdir, &tmp.path().join("session"));
    spec.role = SessionRole::Lead;
    let plan = CodexAdapter::new().prepare(&spec).unwrap();
    assert!(materialize(&plan, &spec).is_err());
}

#[test]
fn missing_git_does_not_relax_workers_or_nested_project_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("project");
    fs::create_dir(&dir).unwrap();
    let mut s = spec(&dir, &tmp.path().join("session"));
    let plan = CodexAdapter::new().prepare(&s).unwrap();
    assert!(matches!(
        materialize(&plan, &s),
        Err(octryx_adapters::AdapterError::GitDirNotFound { .. })
    ));
    cleanup(&plan, &s).unwrap();
    fs::create_dir(tmp.path().join(".git")).unwrap();
    s.role = SessionRole::Lead;
    let plan = CodexAdapter::new().prepare(&s).unwrap();
    assert!(matches!(
        materialize(&plan, &s),
        Err(octryx_adapters::AdapterError::GitDirNotFound { .. })
    ));
}

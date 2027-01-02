use octryx_core::{ExecutionMode, OctryxConfig, OpenWorkersMode};

#[test]
fn default_config_round_trips_through_toml_and_includes_required_profiles() {
    let original = OctryxConfig::default();

    assert_eq!(original.agents["claude"].command, "claude");
    assert_eq!(original.agents["claude"].adapter, "claude-code");
    assert_eq!(original.agents["codex"].command, "codex");
    assert_eq!(original.agents["codex"].adapter, "codex");
    assert_eq!(original.agents["agy"].command, "agy");
    assert_eq!(original.agents["agy"].adapter, "antigravity");
    assert_eq!(original.agents["cursor"].command, "agent");
    assert_eq!(original.agents["cursor"].adapter, "pty-generic");
    assert_eq!(original.ui.prefix_key, "C-]");
    assert_eq!(original.ui.open_workers, OpenWorkersMode::None);
    assert_eq!(original.roles.reviewer.mode, ExecutionMode::Oneshot);
    assert!(original.roles.reviewer.read_only);

    let toml_str = original.to_toml_string().unwrap();
    let parsed = OctryxConfig::from_toml_str(&toml_str).unwrap();
    assert_eq!(parsed, original);

    let template = OctryxConfig::default_template_toml();
    let parsed_template = OctryxConfig::from_toml_str(&template).unwrap();
    assert_eq!(parsed_template, original);
}

#[test]
fn parses_architecture_section_17_example_and_rejects_unknown_fields() {
    let sec17 = r#"
[run]
max_concurrent = 2
budget_minutes = 180

[guardrails]
max_rounds = 3
max_minutes = 45
max_total_minutes = 120
same_failure_threshold = 2
invalid_verdict_threshold = 3
max_causal_depth = 8
max_messages_per_minute = 20

[ui]
prefix_key = "C-]"
open_workers = "none"
status_line = true

[pause]
grace_seconds = 120
keep_checkpoints = false

[daemon]
idle_shutdown_minutes = 10

[agents.claude]
command = "claude"
adapter = "claude-code"
env_allow = ["HOME", "PATH"]

[agents.codex]
command = "codex"
adapter = "codex"
env_allow = ["HOME", "PATH"]

[agents.agy]
command = "agy"
adapter = "antigravity"
env_allow = ["HOME", "PATH"]

[agents.custom]
command = "minha-cli"
adapter = "pty-generic"

[roles.reviewer]
profile = "claude"
mode = "oneshot"
read_only = true

[mcp]
wait_for_events_timeout_seconds = 45
server_timeout_seconds = 300
"#;
    let cfg = OctryxConfig::from_toml_str(sec17).unwrap();
    assert_eq!(cfg.run.close_approved_after_minutes, 15);
    assert_eq!(cfg.agents["custom"].command, "minha-cli");
    assert_eq!(cfg.agents["custom"].env_allow, Vec::<String>::new());

    let empty = OctryxConfig::from_toml_str("").unwrap();
    assert_eq!(empty.run.close_approved_after_minutes, 15);

    let disabled =
        OctryxConfig::from_toml_str("[run]\nclose_approved_after_minutes = 0\n").unwrap();
    assert_eq!(disabled.run.close_approved_after_minutes, 0);

    let custom = OctryxConfig::from_toml_str("[run]\nclose_approved_after_minutes = 30\n").unwrap();
    assert_eq!(custom.run.close_approved_after_minutes, 30);

    let bad = r#"
[run]
max_concurrent = 2
typo_field = true
"#;
    assert!(OctryxConfig::from_toml_str(bad).is_err());
}

#[test]
fn routes_require_human_owned_profiles_and_preserve_review_roles() {
    let global = format!(
        "{}\n{}\n[run.agent_budgets]\nkiro=5000",
        include_str!("../../../docs/workflows.example.toml"),
        include_str!("../../../docs/routing.example.toml")
    );
    let root = std::path::Path::new(".");
    let preview = |project: &str| OctryxConfig::preview(root, root, Some(&global), Some(project));
    for (name, profile) in [("entrega", "claude"), ("seguranca", "codex")] {
        let cfg = preview(&format!("workflow='{name}'")).unwrap().0;
        assert_eq!(cfg.roles.reviewer.profile, profile);
        assert_eq!(cfg.run.routes["implementacao"].standard[0], "kiro");
    }
    for override_text in [
        "[run.routes.implementacao]\npinned='codex'",
        "[agents.codex_complex]\ncommand='other'",
        "[run.agent_budgets]\nkiro=5001",
    ] {
        assert!(preview(&format!("workflow='entrega'\n{override_text}")).is_err());
    }
}

#[test]
fn raw_pty_log_defaults_false_and_cannot_be_enabled_by_project() {
    let default_cfg = OctryxConfig::default();
    assert!(!default_cfg.daemon.raw_pty_log);

    let absent_cfg = OctryxConfig::from_toml_str("[daemon]\nidle_shutdown_minutes = 15\n").unwrap();
    assert!(!absent_cfg.daemon.raw_pty_log);

    let root = std::path::Path::new(".");
    let (empty_cfg, _) = OctryxConfig::preview(root, root, Some(""), Some("")).unwrap();
    assert!(!empty_cfg.daemon.raw_pty_log);

    // Global `raw_pty_log = true` é aceito.
    let (global_on, sources) =
        OctryxConfig::preview(root, root, Some("[daemon]\nraw_pty_log = true\n"), Some(""))
            .unwrap();
    assert!(global_on.daemon.raw_pty_log);
    assert_eq!(sources["daemon.raw_pty_log"], "global");

    // Com global habilitado, projeto pode manter true ou desligar com false.
    let (still_on, _) = OctryxConfig::preview(
        root,
        root,
        Some("[daemon]\nraw_pty_log = true\n"),
        Some("[daemon]\nraw_pty_log = true\n"),
    )
    .unwrap();
    assert!(still_on.daemon.raw_pty_log);

    let (turned_off, _) = OctryxConfig::preview(
        root,
        root,
        Some("[daemon]\nraw_pty_log = true\n"),
        Some("[daemon]\nraw_pty_log = false\n"),
    )
    .unwrap();
    assert!(!turned_off.daemon.raw_pty_log);

    // Projeto tentando ativar quando global é ausente ou false é recusado com erro claro.
    for global in ["", "[daemon]\nraw_pty_log = false\n"] {
        let err = OctryxConfig::preview(
            root,
            root,
            Some(global),
            Some("[daemon]\nraw_pty_log = true\n"),
        )
        .unwrap_err();
        assert!(
            err.contains("daemon.raw_pty_log") && err.contains("octryx.toml"),
            "erro inesperado para global={global:?}: {err}"
        );
    }

    // Template gerado por `octryx init` mantém o padrão desligado.
    let template = OctryxConfig::default_template_toml();
    let parsed_template = OctryxConfig::from_toml_str(&template).unwrap();
    assert!(!parsed_template.daemon.raw_pty_log);
    let (from_template, _) = OctryxConfig::preview(root, root, Some(""), Some(&template)).unwrap();
    assert!(!from_template.daemon.raw_pty_log);
}

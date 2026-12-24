use octryx_core::OctryxConfig;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::{Command, Output};
use tempfile::TempDir;

fn isolated() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in ["project", "bin", "data"] {
        fs::create_dir(dir.path().join(name)).unwrap();
    }
    let fake = dir.path().join("bin/codex");
    fs::write(
        &fake,
        "#!/bin/sh\necho invoked > \"$HOME/invoked\"\nexit 1\n",
    )
    .unwrap();
    fs::set_permissions(fake, fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn cli(dir: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_octryx"));
    cmd.current_dir(dir.path().join("project"))
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", dir.path().join("bin"))
        .env("OCTRYX_DATA_DIR", dir.path().join("data"));
    cmd
}

fn checked(cmd: &mut Command) -> Output {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[test]
fn setup_profiles_share_binary_without_executing_it_and_config_show_tracks_sources() {
    let dir = isolated();
    checked(cli(&dir).args([
        "setup",
        "--yes",
        "--lead-model",
        "model-a",
        "--worker-model",
        "model-b",
        "--notifications",
        "off",
        "--max-concurrent",
        "4",
    ]));
    let path = OctryxConfig::global_path(dir.path());
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    assert!(!dir.path().join("project/octryx.toml").exists());
    let cfg = OctryxConfig::load_project_in(&dir.path().join("project"), dir.path()).unwrap();
    let lead = &cfg.agents[&cfg.roles.lead.unwrap().profile];
    let worker = &cfg.agents[&cfg.roles.worker.unwrap().profile];
    assert_eq!(lead.command, "codex");
    assert_eq!(worker.command, "codex");
    assert_eq!(lead.model.as_deref(), Some("model-a"));
    assert_eq!(worker.model.as_deref(), Some("model-b"));
    assert!(cfg.notify.command.is_empty());
    let previous = fs::read(&path).unwrap();
    checked(cli(&dir).args(["setup", "--project", "--yes", "--max-minutes", "25"]));
    assert_eq!(previous, fs::read(&path).unwrap());
    let show = checked(cli(&dir).args(["config", "show", "--json"]));
    let out: serde_json::Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(out["config"]["run"]["max_concurrent"], 4);
    assert_eq!(out["sources"]["run.max_concurrent"], "global");
    assert_eq!(out["sources"]["guardrails.max_minutes"], "project");
    assert_eq!(out["sources"]["run.budget_minutes"], "default");
    let human = checked(cli(&dir).args(["config", "show"]));
    assert!(String::from_utf8_lossy(&human.stdout).contains("run.max_concurrent = 4  [global]"));
    assert!(!dir.path().join("invoked").exists());
    assert!(!dir.path().join("data/octryxd.sock").exists());
}

#[test]
fn setup_existing_project_preserves_comments_makes_backup_and_keeps_other_profiles() {
    let dir = isolated();
    let project = dir.path().join("project");
    let path = project.join("octryx.toml");
    let raw = "# preservado\n[run]\nbudget_minutes=37\n";
    fs::write(&path, raw).unwrap();
    checked(cli(&dir).args(["setup", "--project", "--yes", "--worker-model", "foo"]));
    let cfg = OctryxConfig::load_project_in(&project, dir.path()).unwrap();
    assert!(cfg.agents.contains_key("claude"));
    assert_eq!(cfg.run.budget_minutes, 37);
    assert!(fs::read_to_string(&path).unwrap().contains("# preservado"));
    let backup = fs::read_dir(&project)
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".bak"))
        .unwrap();
    assert_eq!(fs::read_to_string(backup.path()).unwrap(), raw);
    assert!(!OctryxConfig::global_path(dir.path()).exists());
}

#[test]
fn setup_denies_sessions_invalid_profiles_missing_strict_and_symlinks_before_writing() {
    let dir = isolated();
    let path = dir.path().join("project/octryx.toml");
    for var in ["OCTRYX_SESSION_TOKEN", "OCTRYX_SESSION_ID", "CODEX_SANDBOX"] {
        let out = cli(&dir)
            .args(["setup", "--yes", "--project"])
            .env(var, "1")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("somente o humano"));
    }
    for opts in [
        &["--sandbox-profile", "strict"][..],
        &["--worker", "missing"],
        &["--lead", "cursor", "--lead-model", "x"],
    ] {
        let out = cli(&dir)
            .args(["setup", "--project", "--yes"])
            .args(opts)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!path.exists());
    }
    let other = dir.path().join("other.toml");
    fs::write(&other, "# intacto").unwrap();
    symlink(&other, &path).unwrap();
    let out = cli(&dir)
        .args(["setup", "--project", "--yes"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&other).unwrap(), "# intacto");
}

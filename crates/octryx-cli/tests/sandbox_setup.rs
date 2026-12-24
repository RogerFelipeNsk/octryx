//! Exercita a CLI com um HOME sintético e sem daemon ou clientes.
use octryx_core::OctryxConfig;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

fn invoke(dir: &Path, args: &[&str], answers: &str, agent: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_octryx"));
    let home = dir.join("home");
    let project = dir.join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();
    cmd.env_clear()
        .env("HOME", home)
        .current_dir(project)
        .arg("--data-dir")
        .arg(dir.join("data"))
        .arg("sandbox")
        .args(args);
    if agent {
        cmd.env("OCTRYX_SESSION_ID", "session-test");
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if !answers.is_empty() {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(answers.as_bytes())
            .unwrap();
    }
    child.wait_with_output().unwrap()
}

#[test]
fn sandbox_commands_require_a_human_and_setup_can_be_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for args in [
        &["setup"][..],
        &["check"],
        &["allow", "domain", "example.org"],
    ] {
        let result = invoke(dir, args, "", true);
        assert!(!result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("humano"),
            "{result:?}"
        );
    }
    let result = invoke(dir, &["setup"], "n\n", false);
    assert!(result.status.success(), "{result:?}");
    assert!(!dir.join("project/octryx.toml").exists());
}

#[test]
fn allow_requires_the_exact_path_and_preserves_the_previous_config_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("project/octryx.toml");
    fs::create_dir_all(dir.join("project")).unwrap();
    fs::create_dir_all(dir.join("home/fixture")).unwrap();
    let old = "# preserved\n[policy]\nsandbox_profile='strict'\n[sandbox.strict]\nread=[]\nwrite=[]\ndomains=[]\n";
    fs::write(&path, old).unwrap();
    let args = ["allow", "read", "~/fixture"];
    let result = invoke(dir, &args, "different\ns\n", false);
    assert!(!result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    let result = invoke(dir, &args, "~/fixture\ns\n", false);
    assert!(result.status.success(), "{result:?}");
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.contains("# preserved"));
    let cfg = OctryxConfig::from_toml_str(&saved).unwrap();
    assert_eq!(cfg.sandbox.strict.read, ["~/fixture"]);
    assert!(cfg.sandbox.strict.write.is_empty());
}

#[cfg(target_os = "macos")]
#[test]
fn setup_verifies_before_and_after_save_without_launching_agents() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let result = invoke(
        dir,
        &["setup", "--check", "test -d \"$HOME\""],
        "s\ns\n",
        false,
    );
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        String::from_utf8_lossy(&result.stdout)
            .matches("Isolamento verificado")
            .count(),
        2
    );
    let result = invoke(dir, &["check", "--check", "exit 1"], "", false);
    assert!(!result.status.success(), "{result:?}");
    assert!(!dir.join("data").exists());
}

#[test]
fn dormant_project_paths_need_confirmation_before_enabling_strict() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let path = dir.join("project/octryx.toml");
    fs::create_dir_all(dir.join("project")).unwrap();
    fs::create_dir_all(dir.join("home/fixture")).unwrap();
    let old = "[sandbox.strict]\nread=['~/fixture']\n";
    fs::write(&path, old).unwrap();
    let result = invoke(dir, &["setup"], "s\ns\n", false);
    assert!(!result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("caminho não confirmado"),
        "{result:?}"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), old);
}

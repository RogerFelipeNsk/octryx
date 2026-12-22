use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

const PROCESS_TIMEOUT: Duration = Duration::from_secs(10);

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

fn octryxd_bin() -> PathBuf {
    let sibling = octryx_bin().with_file_name("octryxd");
    if sibling.exists() {
        return sibling;
    }
    let output = run_command(
        Command::new(env!("CARGO")).args(["build", "-p", "octryxd", "--bin", "octryxd"]),
        Duration::from_secs(120),
    );
    assert!(
        output.status.success(),
        "cargo build octryxd falhou: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(sibling.exists(), "binário octryxd não encontrado");
    sibling
}

fn run_command(command: &mut Command, timeout: Duration) -> Output {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn do processo de teste");
    let deadline = Instant::now() + timeout;
    loop {
        if child
            .try_wait()
            .expect("consultar processo de teste")
            .is_some()
        {
            return child
                .wait_with_output()
                .expect("capturar saída do processo");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child
                .wait_with_output()
                .expect("capturar processo após timeout");
            panic!(
                "timeout de {timeout:?} em {command:?}; stdout={:?}; stderr={:?}",
                output.stdout, output.stderr
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn write_exec(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn collect(root: &Path, current: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut children: Vec<_> = fs::read_dir(current)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        children.sort();
        for child in children {
            if child.is_dir() {
                collect(root, &child, out);
            } else {
                out.insert(
                    child.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read(child).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    collect(root, root, &mut out);
    out
}

fn run_doctor(data_dir: &Path, home: &Path, path: &std::ffi::OsStr, cwd: &Path) -> Output {
    run_command(
        Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--json")
            .arg("doctor")
            .current_dir(cwd)
            .env("HOME", home)
            .env("PATH", path),
        PROCESS_TIMEOUT,
    )
}

fn run_doctor_table(
    data_dir: &Path,
    home: &Path,
    path: &std::ffi::OsStr,
    cwd: &Path,
    verbose: bool,
) -> Output {
    let mut command = Command::new(octryx_bin());
    command
        .arg("--data-dir")
        .arg(data_dir)
        .arg("doctor")
        .current_dir(cwd)
        .env("HOME", home)
        .env("PATH", path);
    if verbose {
        command.arg("--verbose");
    }
    run_command(&mut command, PROCESS_TIMEOUT)
}

fn checks(output: &Output) -> Vec<Value> {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "doctor JSON inválido: {error}; stdout={:?}; stderr={:?}",
            output.stdout, output.stderr
        )
    })
}

fn check<'a>(checks: &'a [Value], name: &str) -> &'a Value {
    checks
        .iter()
        .find(|item| item["check"] == name)
        .unwrap_or_else(|| panic!("verificação '{name}' ausente: {checks:?}"))
}

#[test]
fn doctor_reports_versions_hooks_duplicates_and_does_not_change_home() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let first_bin = tmp.path().join("bin-first");
    let second_bin = tmp.path().join("bin-second");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(&first_bin).unwrap();
    fs::create_dir_all(&second_bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    write_exec(
        &first_bin.join("codex"),
        "#!/bin/sh\nprintf 'codex-cli 0.999.0\\n'\n",
    );
    write_exec(&first_bin.join("rtk"), "#!/bin/sh\nexit 0\n");
    write_exec(&second_bin.join("rtk"), "#!/bin/sh\nexit 0\n");
    fs::write(
        home.join(".codex/hooks.json"),
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"rtk hook codex"},{"type":"command","command":"missing-hook --arg"}]}]}}"#,
    )
    .unwrap();
    fs::write(home.join(".claude/settings.json"), "{invalid json").unwrap();
    fs::write(project.join("octryx.toml"), "[notify]\ncommand = []\n").unwrap();
    let path = std::env::join_paths([&first_bin, &second_bin]).unwrap();
    let before = snapshot_tree(&home);

    let output = run_doctor(&data_dir, &home, &path, &project);
    assert_eq!(output.status.code(), Some(1));
    let checks = checks(&output);
    assert!(checks.iter().all(|item| {
        item.get("check").is_some() && item.get("status").is_some() && item.get("detail").is_some()
    }));
    let version = check(&checks, "harness.codex");
    assert_eq!(version["status"], "aviso");
    assert!(version["detail"].as_str().unwrap().contains("0.999.0"));
    assert!(version["detail"].as_str().unwrap().contains("0.179.0"));

    let duplicate = check(&checks, "path.duplicates.rtk");
    assert_eq!(duplicate["status"], "aviso");
    let detail = duplicate["detail"].as_str().unwrap();
    assert!(
        detail
            .find(first_bin.join("rtk").to_str().unwrap())
            .unwrap()
            < detail
                .find(second_bin.join("rtk").to_str().unwrap())
                .unwrap()
    );
    assert_eq!(detail.matches("bytes;").count(), 2);
    assert_eq!(detail.matches("modificado:").count(), 2);

    let missing_hook = check(&checks, "hook.PreToolUse.missing-hook");
    assert_eq!(missing_hook["status"], "erro");
    assert!(
        missing_hook["detail"]
            .as_str()
            .unwrap()
            .contains("missing-hook")
    );
    let malformed_claude = check(&checks, "hooks.claude");
    assert_eq!(malformed_claude["status"], "aviso");
    assert!(
        malformed_claude["detail"]
            .as_str()
            .unwrap()
            .contains("JSON inválido")
    );
    assert_eq!(check(&checks, "notify")["status"], "ok");
    assert_eq!(check(&checks, "daemon")["status"], "ok");
    assert!(check(&checks, "sandbox")["detail"].is_string());
    assert_eq!(snapshot_tree(&home), before, "doctor alterou HOME");
}

#[test]
fn doctor_accepts_missing_data_dir_when_ancestor_is_writable_without_creating_it() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("new-parent").join("data");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("octryx.toml"), "[notify]\ncommand = []\n").unwrap();

    let output = run_doctor(&data_dir, &home, bin.as_os_str(), &project);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let output_checks = checks(&output);
    let data_dir_check = check(&output_checks, "daemon.data_dir");
    assert_eq!(data_dir_check["status"], "ok");
    assert!(
        data_dir_check["detail"]
            .as_str()
            .unwrap()
            .contains("não existe; o daemon cria na primeira subida")
    );
    assert!(!data_dir.exists(), "doctor criou o data_dir");
    assert!(
        !data_dir.parent().unwrap().exists(),
        "doctor criou ancestral"
    );
}

#[test]
fn doctor_reports_error_when_missing_data_dir_has_non_directory_ancestor() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let project = tmp.path().join("project");
    let blocker = tmp.path().join("file-ancestor");
    let data_dir = blocker.join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(&blocker, "not a directory").unwrap();
    fs::write(project.join("octryx.toml"), "[notify]\ncommand = []\n").unwrap();

    let output = run_doctor(&data_dir, &home, bin.as_os_str(), &project);
    assert_eq!(output.status.code(), Some(1));
    let output_checks = checks(&output);
    let data_dir_check = check(&output_checks, "daemon.data_dir");
    assert_eq!(data_dir_check["status"], "erro");
    assert!(!data_dir.exists(), "doctor criou o data_dir");
}

#[test]
fn doctor_deduplicates_repeated_path_directories_and_symlinked_files() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let alias_bin = tmp.path().join("alias-bin");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&alias_bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    write_exec(bin.join("rtk").as_path(), "#!/bin/sh\nexit 0\n");
    symlink(bin.join("rtk"), alias_bin.join("rtk")).unwrap();
    fs::write(
        home.join(".codex/hooks.json"),
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"rtk hook codex"}]}]}}"#,
    )
    .unwrap();
    fs::write(project.join("octryx.toml"), "[notify]\ncommand = []\n").unwrap();
    let path = std::env::join_paths([&bin, &bin, &alias_bin]).unwrap();

    let output = run_doctor(&data_dir, &home, &path, &project);
    assert!(output.status.success());
    let output_checks = checks(&output);
    let rtk = check(&output_checks, "path.duplicates.rtk");
    assert_eq!(rtk["status"], "ok");
    assert!(rtk["detail"].as_str().unwrap().contains("um executável"));
}

#[test]
fn doctor_table_filters_ok_hook_checks_unless_verbose_but_json_is_complete() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    write_exec(bin.join("rtk").as_path(), "#!/bin/sh\nexit 0\n");
    fs::write(
        home.join(".codex/hooks.json"),
        r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"rtk hook codex"},{"type":"command","command":"missing-hook x"}]}]}}"#,
    )
    .unwrap();
    fs::write(project.join("octryx.toml"), "[notify]\ncommand = []\n").unwrap();

    let quiet = run_doctor_table(&data_dir, &home, bin.as_os_str(), &project, false);
    assert_eq!(quiet.status.code(), Some(1));
    let quiet = String::from_utf8_lossy(&quiet.stdout);
    assert!(quiet.contains("hooks.codex"), "resumo por arquivo sumiu");
    assert!(quiet.contains("hook.PreToolUse.missing-hook"));
    assert!(!quiet.contains("hook.PreToolUse.rtk"));
    assert!(!quiet.contains("path.duplicates.rtk"));

    let verbose = run_doctor_table(&data_dir, &home, bin.as_os_str(), &project, true);
    let verbose = String::from_utf8_lossy(&verbose.stdout);
    assert!(verbose.contains("hook.PreToolUse.rtk"));
    assert!(verbose.contains("path.duplicates.rtk"));

    let json = run_doctor(&data_dir, &home, bin.as_os_str(), &project);
    let json_checks = checks(&json);
    assert_eq!(check(&json_checks, "hook.PreToolUse.rtk")["status"], "ok");
    assert_eq!(check(&json_checks, "path.duplicates.rtk")["status"], "ok");
}

#[test]
fn doctor_checks_notify_daemon_stopped_and_long_socket() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    let path = bin.as_os_str();

    fs::write(
        project.join("octryx.toml"),
        "[notify]\ncommand = [\"/example/missing-notify\"]\n",
    )
    .unwrap();
    let broken = run_doctor(&data_dir, &home, path, &project);
    assert_eq!(broken.status.code(), Some(1));
    let broken_checks = checks(&broken);
    assert_eq!(check(&broken_checks, "notify")["status"], "erro");
    assert_eq!(check(&broken_checks, "daemon")["status"], "ok");
    assert!(
        check(&broken_checks, "daemon")["detail"]
            .as_str()
            .unwrap()
            .contains("sobe sob demanda")
    );

    fs::write(project.join("octryx.toml"), "[notify]\ncommand = []\n").unwrap();
    let disabled = run_doctor(&data_dir, &home, path, &project);
    assert!(
        disabled.status.success(),
        "{}",
        String::from_utf8_lossy(&disabled.stdout)
    );
    assert_eq!(check(&checks(&disabled), "notify")["status"], "ok");

    let long_data_dir = tmp.path().join("x".repeat(100));
    let too_long = run_doctor(&long_data_dir, &home, path, &project);
    assert_eq!(too_long.status.code(), Some(1));
    assert_eq!(check(&checks(&too_long), "daemon.socket")["status"], "erro");
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn start_daemon(data_dir: &Path, home: &Path, path: &std::ffi::OsStr) -> ChildGuard {
    let child = Command::new(octryxd_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .env("HOME", home)
        .env("PATH", path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn octryxd de teste");
    let mut guard = ChildGuard(Some(child));
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    loop {
        if data_dir.join("octryxd.sock").exists() {
            let output = run_command(
                Command::new(octryx_bin())
                    .arg("--data-dir")
                    .arg(data_dir)
                    .arg("status")
                    .env("HOME", home)
                    .env("PATH", path),
                PROCESS_TIMEOUT,
            );
            if output.status.success() {
                return guard;
            }
        }
        assert!(Instant::now() < deadline, "octryxd de teste não subiu");
        thread::sleep(Duration::from_millis(20));
        let _ = &mut guard;
    }
}

#[test]
fn doctor_reports_live_daemon_pid_version_and_ended_run_trust() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        project.join("octryx.toml"),
        "[agents.fake]\ncommand = \"/bin/sleep\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n\n[pause]\ngrace_seconds = 1\n\n[notify]\ncommand = []\n",
    )
    .unwrap();
    let path = bin.as_os_str();
    let _daemon = start_daemon(&data_dir, &home, path);

    let live = run_doctor(&data_dir, &home, path, &project);
    assert!(
        live.status.success(),
        "{}",
        String::from_utf8_lossy(&live.stdout)
    );
    let live_checks = checks(&live);
    let daemon = check(&live_checks, "daemon");
    assert_eq!(daemon["status"], "ok");
    let detail = daemon["detail"].as_str().unwrap();
    assert!(detail.contains("pid="));
    assert!(detail.contains("versão="));

    let spawn = run_command(
        Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(&data_dir)
            .arg("--json")
            .arg("spawn")
            .arg("fake")
            .arg("--role")
            .arg("lead")
            .arg("--workdir")
            .arg(&project)
            .arg("--")
            .arg("30")
            .current_dir(&project)
            .env("HOME", &home)
            .env("PATH", path),
        PROCESS_TIMEOUT,
    );
    assert!(
        spawn.status.success(),
        "{}",
        String::from_utf8_lossy(&spawn.stderr)
    );
    let spawned: Value = serde_json::from_slice(&spawn.stdout).unwrap();
    let session_id = spawned["session_id"].as_str().unwrap();
    let run_id = format!("run-{session_id}");

    let ended = run_command(
        Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(&data_dir)
            .arg("end")
            .arg(&run_id)
            .current_dir(&project)
            .env("HOME", &home)
            .env("PATH", path),
        PROCESS_TIMEOUT,
    );
    assert!(
        ended.status.success(),
        "{}",
        String::from_utf8_lossy(&ended.stderr)
    );

    let registry = data_dir.join("trust-cleanup");
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join(format!("{session_id}.json")),
        serde_json::to_vec(&serde_json::json!([{
            "adapter": "codex",
            "config_file": home.join(".codex/config.toml"),
            "key": project.display().to_string(),
            "run_id": run_id,
        }]))
        .unwrap(),
    )
    .unwrap();

    let with_trust = run_doctor(&data_dir, &home, path, &project);
    assert!(
        with_trust.status.success(),
        "{}",
        String::from_utf8_lossy(&with_trust.stdout)
    );
    let trust_checks = checks(&with_trust);
    let trust_check = check(&trust_checks, &format!("trust.{session_id}"));
    assert_eq!(trust_check["status"], "aviso");
    assert!(
        trust_check["detail"]
            .as_str()
            .unwrap()
            .contains("encerrada")
    );
    assert!(
        trust_check["detail"]
            .as_str()
            .unwrap()
            .contains(&project.display().to_string())
    );
}

#[test]
fn doctor_warns_when_lead_or_worker_sandbox_is_none() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin = tmp.path().join("bin");
    let project = tmp.path().join("project");
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::write(
        project.join("octryx.toml"),
        "[notify]\ncommand = []\n[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n",
    )
    .unwrap();

    let output = run_doctor(&data_dir, &home, bin.as_os_str(), &project);
    let output_checks = checks(&output);
    let lead = check(&output_checks, "sandbox.lead");
    assert_eq!(lead["status"], "aviso");
    assert!(lead["detail"].as_str().unwrap().contains("lead_sandbox"));

    let worker = check(&output_checks, "sandbox.worker");
    assert_eq!(worker["status"], "aviso");
    assert!(
        worker["detail"]
            .as_str()
            .unwrap()
            .contains("worker_sandbox")
    );
}

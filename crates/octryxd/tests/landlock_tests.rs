#![cfg(target_os = "linux")]

use octryx_adapters::LandlockRules;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn launcher() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx-sandbox"))
}

#[test]
fn landlock_probe_reports_kernel_abi_two_or_newer() {
    let mut child = Command::new(launcher())
        .arg("--probe")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "landlock --probe timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .starts_with("landlock abi>=2")
    );
}
fn rules_file(dir: &TempDir, rules: &LandlockRules) -> PathBuf {
    let path = dir.path().join("rules.json");
    std::fs::write(&path, serde_json::to_vec(rules).unwrap()).unwrap();
    path
}
fn rules(read: Vec<PathBuf>, write_dirs: Vec<PathBuf>, write_files: Vec<PathBuf>) -> LandlockRules {
    LandlockRules {
        version: 1,
        read,
        write_dirs,
        write_files,
    }
}
fn system_reads() -> Vec<PathBuf> {
    ["/bin", "/lib", "/lib64", "/usr", "/etc/ld.so.cache"]
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect()
}
fn launch(path: &std::path::Path, program: &str, args: &[&str]) -> Child {
    Command::new(launcher())
        .arg("--rules")
        .arg(path)
        .arg("--")
        .arg(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}
fn wait(mut child: Child) -> std::process::Output {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("launcher test timed out");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn sh(path: &std::path::Path, script: &str) -> std::process::Output {
    wait(launch(path, "/bin/sh", &["-c", script]))
}

#[test]
fn landlock_lets_write_only_in_allowed_temp_directory() {
    let temp = TempDir::new().unwrap();
    let allowed = temp.path().join("allowed");
    let denied = temp.path().join("denied");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&denied).unwrap();
    let json = rules(system_reads(), vec![allowed.clone()], vec![]);
    let path = rules_file(&temp, &json);
    assert!(
        sh(&path, &format!("echo ok > {}/x", allowed.display()))
            .status
            .success()
    );
    let output = sh(&path, &format!("echo nope > {}/x", denied.display()));
    assert!(!output.status.success());
}

#[test]
fn landlock_limits_read_access_to_allowed_temp_directory() {
    let temp = TempDir::new().unwrap();
    let allowed = temp.path().join("allowed");
    let denied = temp.path().join("denied");
    std::fs::create_dir_all(&allowed).unwrap();
    std::fs::create_dir_all(&denied).unwrap();
    std::fs::write(allowed.join("readme"), "allowed").unwrap();
    std::fs::write(denied.join("secret"), "denied").unwrap();
    let mut readable = system_reads();
    readable.push(allowed);
    let path = rules_file(&temp, &rules(readable, vec![], vec![]));
    assert!(
        sh(
            &path,
            &format!("cat {}/readme", temp.path().join("allowed").display())
        )
        .status
        .success()
    );
    assert!(
        !sh(&path, &format!("cat {}/secret", denied.display()))
            .status
            .success()
    );
}

#[test]
fn landlock_creates_missing_write_directory_before_restricting() {
    let temp = TempDir::new().unwrap();
    let missing = temp.path().join("new/nested");
    let path = rules_file(&temp, &rules(system_reads(), vec![missing.clone()], vec![]));
    assert!(
        sh(&path, &format!("echo made > {}/file", missing.display()))
            .status
            .success()
    );
    assert_eq!(
        std::fs::read_to_string(missing.join("file"))
            .unwrap()
            .trim(),
        "made"
    );
}

#[test]
fn landlock_rejects_invalid_json_without_running_program() {
    let temp = TempDir::new().unwrap();
    let bad = temp.path().join("bad.json");
    std::fs::write(&bad, "not json").unwrap();
    assert_eq!(
        wait(launch(&bad, "/bin/sh", &["-c", "touch should-not-exist"]))
            .status
            .code(),
        Some(70)
    );
    assert!(!temp.path().join("should-not-exist").exists());
}

#[test]
fn landlock_preserves_program_arguments_and_exit_code() {
    let temp = TempDir::new().unwrap();
    let path = rules_file(&temp, &rules(system_reads(), vec![], vec![]));
    let output = wait(launch(
        &path,
        "/bin/sh",
        &["-c", "printf '%s' \"$1\"; exit 23", "argv0", "forwarded"],
    ));
    assert_eq!(output.status.code(), Some(23));
    assert_eq!(output.stdout, b"forwarded");
}

#[test]
fn landlock_denies_sensitive_and_other_harness_reads_but_allows_own_allowed_and_neighbor() {
    use octryx_adapters::{
        Adapter, ClaudeAdapter, SandboxKind, SandboxSpec, all_harness_credential_paths,
        generate_landlock_rules, resolve_deny_read,
    };
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let work = temp.path().join("work");
    let data = temp.path().join("data");
    let scratch = temp.path().join("scratch");
    for path in [&home, &work, &data, &scratch] {
        std::fs::create_dir_all(path).unwrap();
    }
    let default_files = [
        ".ssh/id_example",
        ".aws/credentials",
        ".gnupg/secring",
        ".netrc",
        ".config/gh/hosts.yml",
        ".docker/config.json",
        ".npmrc",
        ".git-credentials",
        ".cargo/credentials.toml",
    ];
    // `.kube` fica propositalmente ausente para provar que pastas ausentes não derrubam o spawn.
    let cred_files = all_harness_credential_paths();
    for rel in default_files.iter().chain(cred_files.iter()) {
        // Deixa `.local/share/kiro-cli/data.sqlite3` ausente também.
        if *rel == ".local/share/kiro-cli/data.sqlite3" {
            continue;
        }
        let full = home.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, "example-secret").unwrap();
    }
    let locked = home.join(".config/locked");
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let neighbor = home.join("vizinho.txt");
    std::fs::write(&neighbor, "example-ok").unwrap();

    let claude = ClaudeAdapter::new();
    let mut cfg_deny = octryx_core::OctryxConfig::default()
        .policy
        .sandbox_deny_read;
    cfg_deny.push("~/.config/locked/secret".to_string());
    let allow_read = vec!["~/.npmrc".to_string()];

    // 1. Worker Claude com ~/.npmrc liberado.
    let worker_spec = SandboxSpec {
        kind: SandboxKind::Worker,
        workdir: work.clone(),
        git: None,
        home: home.clone(),
        tmp_dirs: vec![scratch.clone()],
        state_dirs: claude.sandbox_state_dirs(&home),
        extra_writable: Vec::new(),
        deny_read: resolve_deny_read(
            SandboxKind::Worker,
            &home,
            Some(&claude),
            &[],
            &cfg_deny,
            &allow_read,
        ),
        data_dir: data.clone(),
    };
    let worker_rules = generate_landlock_rules(&worker_spec).unwrap();
    let worker_rules_path = rules_file(&temp, &worker_rules);
    let mut worker_script = String::from("set -e\n");
    for rel in [
        ".claude/.credentials.json",
        ".claude.json",
        ".npmrc",
        "vizinho.txt",
    ] {
        worker_script.push_str(&format!("cat '{}' >/dev/null\n", home.join(rel).display()));
    }
    worker_script.push_str(&format!(
        "printf updated >> '{}'\n",
        home.join(".claude/.credentials.json").display()
    ));
    for rel in default_files.iter().chain(cred_files.iter()) {
        if *rel == ".local/share/kiro-cli/data.sqlite3"
            || matches!(
                *rel,
                ".claude/.credentials.json" | ".claude.json" | ".claude/backups" | ".npmrc"
            )
        {
            continue;
        }
        worker_script.push_str(&format!(
            "if cat '{}' >/dev/null 2>&1; then echo 'LEU {}' >&2; exit 41; fi\n",
            home.join(rel).display(),
            rel
        ));
    }
    let output = sh(&worker_rules_path, &worker_script);
    assert!(
        output.status.success(),
        "worker landlock falhou ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    // 2. Checks sem liberações: nega todas as credenciais e padrões, mas lê vizinho.
    let checks_spec = SandboxSpec {
        kind: SandboxKind::Checks,
        workdir: work,
        git: None,
        home: home.clone(),
        tmp_dirs: vec![scratch],
        state_dirs: Vec::new(),
        extra_writable: Vec::new(),
        deny_read: resolve_deny_read(SandboxKind::Checks, &home, None, &[], &cfg_deny, &[]),
        data_dir: data,
    };
    let checks_rules = generate_landlock_rules(&checks_spec).unwrap();
    let checks_rules_path = rules_file(&temp, &checks_rules);
    let mut checks_script = format!("set -e\ncat '{}' >/dev/null\n", neighbor.display());
    for rel in default_files.iter().chain(cred_files.iter()) {
        if *rel == ".local/share/kiro-cli/data.sqlite3" {
            continue;
        }
        checks_script.push_str(&format!(
            "if cat '{}' >/dev/null 2>&1; then echo 'CHECK LEU {}' >&2; exit 42; fi\n",
            home.join(rel).display(),
            rel
        ));
    }
    let output = sh(&checks_rules_path, &checks_script);
    let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700));
    assert!(
        output.status.success(),
        "checks landlock falhou ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn landlock_skips_allowed_paths_that_vanished_before_launch() {
    let temp = TempDir::new().unwrap();
    let gone = temp.path().join("sumiu.tmp");
    let mut read = system_reads();
    read.push(gone.clone());
    let path = rules_file(&temp, &rules(read, vec![], vec![gone]));
    let output = sh(&path, "echo ok");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

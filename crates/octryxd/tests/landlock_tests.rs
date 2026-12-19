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

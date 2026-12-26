use std::process::Command;

#[test]
fn isolated_release_update() {
    let status = Command::new("python3")
        .args([
            "-I",
            "-B",
            "tests/fixtures/update.py",
            env!("CARGO_BIN_EXE_octryx"),
            env!("CARGO_PKG_VERSION"),
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn real_daemon_guards_and_recovery() {
    let cli = std::path::Path::new(env!("CARGO_BIN_EXE_octryx"));
    assert!(
        Command::new(env!("CARGO"))
            .args(["build", "-p", "octryxd", "--bin", "octryxd"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("python3")
            .args(["-I", "-B", "tests/fixtures/update_recovery.py"])
            .arg(cli)
            .arg(env!("CARGO_PKG_VERSION"))
            .status()
            .unwrap()
            .success()
    );
}

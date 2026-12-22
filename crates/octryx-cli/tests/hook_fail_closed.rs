use std::io::Write;
use std::process::{Command, Output, Stdio};

fn hook(harness: &str, event: &str, payload: &str, token: Option<&str>) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_octryx"));
    cmd.args([
        "--data-dir",
        dir.path().to_str().unwrap(),
        "hook",
        harness,
        event,
    ])
    .env("HOME", dir.path())
    .env_remove("OCTRYX_SESSION_TOKEN")
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    if let Some(token) = token {
        cmd.env("OCTRYX_SESSION_TOKEN", token);
    }
    let mut child = cmd.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn erros_negam_uso_de_ferramenta() {
    for harness in ["claude-code", "codex", "kiro", "antigravity"] {
        let event = if harness == "kiro" {
            "preToolUse"
        } else {
            "PreToolUse"
        };
        for (payload, token, causa) in [
            ("{}", Some("token"), "daemon indisponível"),
            ("{", Some("token"), "JSON inválido"),
            ("{}", None, "sessão sem token"),
            ("{}", Some(""), "sessão sem token"),
        ] {
            let out = hook(harness, event, payload, token);
            if harness == "antigravity" {
                assert!(out.status.success(), "{harness}: {out:?}");
                let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
                assert_eq!(value["decision"], "deny");
                assert!(value["reason"].as_str().unwrap().contains(causa));
            } else {
                assert_eq!(out.status.code(), Some(2), "{harness}: {out:?}");
                assert!(String::from_utf8_lossy(&out.stderr).contains(causa));
            }
        }
        assert!(hook(harness, "Stop", "{}", Some("token")).status.success());
    }
}

#[cfg(unix)]
#[test]
fn daemon_sem_resposta_nega_no_prazo() {
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (_stream, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_secs(3));
    });
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_octryx"))
        .args([
            "--data-dir",
            dir.path().to_str().unwrap(),
            "hook",
            "--deadline-secs",
            "1",
            "claude-code",
            "PreToolUse",
        ])
        .env("HOME", dir.path())
        .env("OCTRYX_SESSION_TOKEN", "token")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"{}").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("tempo"));
    assert!(start.elapsed() < Duration::from_secs(3));
    server.join().unwrap();
}

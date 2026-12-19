//! Critério de aceite da TASK-B1: o harness falso da CLI.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn harness_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_harness.py")
}

struct KillOnDrop {
    child: Option<std::process::Child>,
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[test]
fn fake_harness_emits_osc_permission_and_exits() {
    let child = Command::new("python3")
        .args(["-u", harness_path().to_str().expect("utf-8")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("python3 para o harness falso");
    let mut guard = KillOnDrop { child: Some(child) };
    let pid = guard.child.as_ref().unwrap().id();
    {
        let child = guard.child.as_mut().unwrap();
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"hello\nperm\nexit\n")
            .expect("escrever comandos");
        drop(child.stdin.take());
    }

    let child = guard.child.take().unwrap();
    let worker = std::thread::spawn(move || child.wait_with_output());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.is_finished() {
        if Instant::now() >= deadline {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            let _ = worker.join();
            panic!("harness falso não encerrou");
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let output = worker.join().unwrap().expect("wait harness");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("fake> "), "prompt ausente: {stdout:?}");
    assert!(
        stdout.contains("\u{1b}]7501;state=working\u{7}"),
        "OSC working ausente: {stdout:?}"
    );
    assert!(
        stdout.contains("\u{1b}]7501;state=idle\u{7}"),
        "OSC idle ausente: {stdout:?}"
    );
    assert!(
        stdout.contains("\u{1b}]7501;state=blocked:kind=permission\u{7}"),
        "OSC blocked ausente: {stdout:?}"
    );
    assert!(
        stdout.contains("Allow?"),
        "texto de permissão ausente: {stdout:?}"
    );
    assert!(
        stdout.contains("bye\n"),
        "saída de exit ausente: {stdout:?}"
    );
}

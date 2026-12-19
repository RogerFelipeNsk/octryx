use std::sync::{Arc, Mutex};
use std::time::Duration;

use octryx_core::{OscSequence, ScreenView};
use octryx_pty::{PtySession, SessionCallbacks, SpawnSpec, TerminalEmulator};
use tempfile::TempDir;

fn base_spec(cwd: &std::path::Path, program: &str, args: &[&str]) -> SpawnSpec {
    SpawnSpec {
        program: program.to_string(),
        args: args.iter().map(|s| (*s).to_string()).collect(),
        cwd: cwd.to_path_buf(),
        env: vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            ("TERM".to_string(), "xterm-256color".to_string()),
        ],
        cols: 60,
        rows: 16,
        raw_log: None,
        ring_capacity: 16 * 1024,
    }
}

#[test]
fn screen_view_tracks_clear_and_cursor_moves_from_live_process() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &[
            "-c",
            r#"printf 'antes do clear\r\nlinha velha'; printf '\033[2J\033[3;5HOla Tela\033[5;2HFim'"#,
        ],
    );

    let session = PtySession::spawn(spec).unwrap();
    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let snap = session.screen();
    assert_eq!(snap.size(), (60, 16));
    assert_eq!(snap.row_text(2), "    Ola Tela");
    assert_eq!(snap.row_text(4), " Fim");
    assert_eq!(snap.cursor(), (4, 4));
    let full = snap.text();
    assert!(full.contains("Ola Tela"));
    assert!(full.contains("Fim"));
    assert!(!full.contains("antes do clear"));
}

#[test]
fn redraw_bytes_from_session_reproduces_screen_in_empty_emulator() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &[
            "-c",
            r#"printf '\033[2J\033[2;4H\033[33mPainel\033[0m\033[4;2HPronto'"#,
        ],
    );

    let session = PtySession::spawn(spec).unwrap();
    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let snap = session.screen();
    let redraw = session.redraw_bytes();

    let mut target = TerminalEmulator::new(60, 16).unwrap();
    target.process(&redraw);

    assert_eq!(target.screen().text(), snap.text());
    assert_eq!(target.screen().cursor(), snap.cursor());
}

#[test]
fn extracts_osc_sequences_from_live_session_including_split_writes() {
    let dir = TempDir::new().unwrap();
    let captured = Arc::new(Mutex::new(Vec::<OscSequence>::new()));
    let captured_cb = Arc::clone(&captured);

    let py = r#"
import sys, time
sys.stdout.write("\x1b]7501;state=work")
sys.stdout.flush()
time.sleep(0.03)
sys.stdout.write("ing:app=codex\x07")
sys.stdout.flush()
time.sleep(0.03)
sys.stdout.write("\x1b]7501;state=blocked:app=codex:kind=permission\x1b\\")
sys.stdout.write("\x1b]7501;state=clear\x07")
sys.stdout.flush()
"#;
    let spec = base_spec(dir.path(), "python3", &["-c", py]);

    let session = PtySession::spawn_with_callbacks(
        spec,
        SessionCallbacks {
            on_osc: Some(Arc::new(move |seq| {
                captured_cb.lock().unwrap().push(seq);
            })),
            ..SessionCallbacks::default()
        },
    )
    .unwrap();
    let rx = session.subscribe_osc();

    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let cb_seqs = captured.lock().unwrap().clone();
    assert_eq!(
        cb_seqs,
        vec![
            OscSequence {
                code: 7501,
                data: "state=working:app=codex".to_string(),
            },
            OscSequence {
                code: 7501,
                data: "state=blocked:app=codex:kind=permission".to_string(),
            },
            OscSequence {
                code: 7501,
                data: "state=clear".to_string(),
            },
        ]
    );
    // O subscriber por canal pode ter perdido o primeiro se chegou antes do subscribe,
    // mas deve receber pelo menos o que chegou depois ou todos; drain não deve travar.
    let _drained: Vec<_> = rx.try_iter().collect();
}

#[test]
fn csi_6n_auto_replies_only_when_no_client_is_connected() {
    let dir = TempDir::new().unwrap();
    let py = r#"
import os, select, sys, termios, tty

fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
try:
    tty.setraw(fd)
    # Move cursor para linha 4, coluna 10 (base 1) e pede posição com CSI 6 n
    os.write(sys.stdout.fileno(), b"\x1b[2J\x1b[4;10H\x1b[6n")
    buf = b""
    while True:
        r, _, _ = select.select([fd], [], [], 0.4)
        if not r:
            break
        chunk = os.read(fd, 64)
        if not chunk:
            break
        buf += chunk
        if b"R" in buf:
            break
    os.write(sys.stdout.fileno(), b"\r\nREPLY:" + repr(buf).encode() + b"\r\n")
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;

    // 1. Sem cliente conectado -> sessão responde ESC[4;10R automaticamente
    let spec_no_client = base_spec(dir.path(), "python3", &["-c", py]);
    let session_no_client = PtySession::spawn(spec_no_client).unwrap();
    assert_eq!(session_no_client.wait(), Some(0));
    assert!(session_no_client.wait_eof(Duration::from_secs(2)));
    let screen_no_client = session_no_client.screen().text();
    assert!(
        screen_no_client.contains("REPLY:b'\\x1b[4;10R'"),
        "esperava resposta CSI 6 n sem cliente:\n{screen_no_client}"
    );

    // 2. Com cliente conectado (simulado) -> sessão NÃO responde
    let spec_with_client = base_spec(dir.path(), "python3", &["-c", py]);
    let session_with_client = PtySession::spawn_with_callbacks(
        spec_with_client,
        SessionCallbacks {
            initial_client_connected: true,
            ..SessionCallbacks::default()
        },
    )
    .unwrap();
    assert!(session_with_client.has_connected_client());
    assert_eq!(session_with_client.wait(), Some(0));
    assert!(session_with_client.wait_eof(Duration::from_secs(2)));
    let screen_with_client = session_with_client.screen().text();
    assert!(
        screen_with_client.contains("REPLY:b''"),
        "sessão não deveria responder CSI 6 n com cliente conectado:\n{screen_with_client}"
    );
}

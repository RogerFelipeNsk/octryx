use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::kill as signal_process;
use nix::unistd::Pid;
use octryx_core::{OscSequence, ScreenView, SessionId};
use octryx_pty::{PtySession, SessionManager, SessionObserver, SpawnSpec, TerminalEmulator};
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
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 32 * 1024,
    }
}

fn process_group_empty(pgid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let pgid = i32::try_from(pgid).expect("process group id fits i32");
        if matches!(
            signal_process(Pid::from_raw(-pgid), None),
            Err(Errno::ESRCH)
        ) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn collect_until(
    rx: &std::sync::mpsc::Receiver<Vec<u8>>,
    needle: &[u8],
    timeout: Duration,
) -> Vec<u8> {
    let deadline = Instant::now() + timeout;
    let mut buf = Vec::new();
    while Instant::now() < deadline {
        if buf.windows(needle.len()).any(|w| w == needle) {
            break;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(rem.min(Duration::from_millis(50))) {
            Ok(chunk) => buf.extend_from_slice(&chunk),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    buf
}

#[test]
fn two_clients_receive_same_live_bytes_and_late_client_gets_redraw() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &[
            "-c",
            // Não deixe um CRLF da primeira fase pendente ao conectar o terceiro cliente.
            "read _; printf PHASE_ONE; read _; echo PHASE_TWO_LIVE; read _; echo PHASE_THREE",
        ],
    );

    let session = PtySession::spawn(spec).unwrap();
    let c1 = session.attach((80, 24)).unwrap();
    let c2 = session.attach((80, 24)).unwrap();
    assert_eq!(session.subscriber_count(), 2);
    assert!(session.has_connected_client());
    c1.write(b"\r").unwrap();

    // Aguarda PHASE_ONE chegar nos dois clientes ao vivo
    let b1 = collect_until(c1.receiver(), b"PHASE_ONE", Duration::from_secs(3));
    let b2 = collect_until(c2.receiver(), b"PHASE_ONE", Duration::from_secs(3));
    assert!(
        String::from_utf8_lossy(&b1).contains("PHASE_ONE"),
        "c1 não recebeu PHASE_ONE"
    );
    assert_eq!(b1, b2, "os dois clientes devem receber os mesmos bytes");

    // Terceiro cliente conecta depois e deve receber a tela atual no initial_redraw
    assert!(session.wait_for_screen(Duration::from_secs(2), |s| s.text().contains("PHASE_ONE")));
    let c3 = session.attach((80, 24)).unwrap();
    assert_eq!(session.subscriber_count(), 3);

    let mut emu = TerminalEmulator::new(80, 24).unwrap();
    emu.process(c3.initial_redraw());
    assert!(
        emu.screen().text().contains("PHASE_ONE"),
        "redesenhado inicial do c3 não contém PHASE_ONE:\n{}",
        emu.screen().text()
    );

    // Avança sessão: todos os três clientes recebem PHASE_TWO_LIVE ao vivo
    c1.write(b"\r").unwrap();
    let live1 = collect_until(c1.receiver(), b"PHASE_TWO_LIVE", Duration::from_secs(3));
    let live2 = collect_until(c2.receiver(), b"PHASE_TWO_LIVE", Duration::from_secs(3));
    let live3 = collect_until(c3.receiver(), b"PHASE_TWO_LIVE", Duration::from_secs(3));
    assert!(String::from_utf8_lossy(&live1).contains("PHASE_TWO_LIVE"));
    assert_eq!(live1, live2);
    assert_eq!(live2, live3);

    // Detach explícito e por Drop reduzem contagem e reabilitam modo sem cliente
    c2.detach();
    assert_eq!(session.subscriber_count(), 2);
    drop(c3);
    assert_eq!(session.subscriber_count(), 1);
    c1.write(b"\r").unwrap();
    drop(c1);
    assert_eq!(session.subscriber_count(), 0);
    assert!(!session.has_connected_client());

    assert_eq!(session.wait(), Some(0));
}

#[test]
fn focus_of_another_client_resizes_pty_and_child_observes_new_size() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &["-c", "echo READY; read _; stty size; read _; stty size"],
    );

    let session = PtySession::spawn(spec).unwrap();
    assert!(session.wait_for_screen(Duration::from_secs(3), |s| s.text().contains("READY")));

    // Primeiro cliente (80x24) recebe foco inicial; segundo cliente (105x33) não rouba foco até focus()
    let c1 = session.attach((80, 24)).unwrap();
    let c2 = session.attach((105, 33)).unwrap();
    assert_eq!(session.size(), (80, 24));

    c2.focus().unwrap();
    assert_eq!(session.size(), (105, 33));
    c1.write(b"\r").unwrap();
    assert!(
        session.wait_for_screen(Duration::from_secs(3), |s| s.text().contains("33 105")),
        "esperava 33 105 na tela após focus() de c2:\n{}",
        session.screen().text()
    );

    c1.focus().unwrap();
    assert_eq!(session.size(), (80, 24));
    c1.write(b"\r").unwrap();
    assert!(
        session.wait_for_screen(Duration::from_secs(3), |s| s.text().contains("24 80")),
        "esperava 24 80 na tela após focus() de c1:\n{}",
        session.screen().text()
    );

    assert_eq!(session.wait(), Some(0));
}

#[derive(Default)]
struct RecordingObserver {
    spawns: Mutex<Vec<(SessionId, u32)>>,
    outputs: Mutex<Vec<(SessionId, Vec<u8>)>>,
    oscs: Mutex<Vec<(SessionId, OscSequence)>>,
    exits: Mutex<Vec<(SessionId, Option<i32>)>>,
}

impl SessionObserver for RecordingObserver {
    fn on_spawn(&self, session_id: &SessionId, pid: u32) {
        self.spawns.lock().unwrap().push((session_id.clone(), pid));
    }

    fn on_output(&self, session_id: &SessionId, bytes: &[u8]) {
        self.outputs
            .lock()
            .unwrap()
            .push((session_id.clone(), bytes.to_vec()));
    }

    fn on_osc(&self, session_id: &SessionId, seq: &OscSequence) {
        self.oscs
            .lock()
            .unwrap()
            .push((session_id.clone(), seq.clone()));
    }

    fn on_exit(&self, session_id: &SessionId, code: Option<i32>) {
        self.exits.lock().unwrap().push((session_id.clone(), code));
    }
}

#[test]
fn session_manager_observer_receives_spawn_output_osc_and_exit() {
    let dir = TempDir::new().unwrap();
    let observer = Arc::new(RecordingObserver::default());
    let manager = SessionManager::with_observer(Arc::clone(&observer) as Arc<dyn SessionObserver>);

    let id = SessionId::new("sess-codex-1").unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &[
            "-c",
            r#"printf '\033]7501;state=working:app=codex\007hello\033]7501;state=clear\033\\'; exit 9"#,
        ],
    );

    let session = manager.spawn(id.clone(), spec).unwrap();
    assert!(manager.get(&id).is_some());
    assert_eq!(manager.list().len(), 1);

    assert_eq!(session.wait(), Some(9));
    assert!(session.wait_eof(Duration::from_secs(2)));

    // Aguarda on_exit disparar após o EOF
    let deadline = Instant::now() + Duration::from_secs(2);
    while observer.exits.lock().unwrap().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(observer.spawns.lock().unwrap().len(), 1);
    assert_eq!(
        observer.spawns.lock().unwrap()[0],
        (id.clone(), session.pid())
    );

    let all_out: Vec<u8> = observer
        .outputs
        .lock()
        .unwrap()
        .iter()
        .flat_map(|(_, b)| b.iter().copied())
        .collect();
    assert!(String::from_utf8_lossy(&all_out).contains("hello"));

    let oscs = observer.oscs.lock().unwrap().clone();
    assert_eq!(
        oscs,
        vec![
            (
                id.clone(),
                OscSequence {
                    code: 7501,
                    data: "state=working:app=codex".to_string(),
                }
            ),
            (
                id.clone(),
                OscSequence {
                    code: 7501,
                    data: "state=clear".to_string(),
                }
            ),
        ]
    );

    let exits = observer.exits.lock().unwrap().clone();
    assert_eq!(exits, vec![(id, Some(9))]);
}

#[test]
fn session_manager_kill_all_and_drop_leave_no_orphans() {
    let dir = TempDir::new().unwrap();

    // 1. Teste explícito de kill_all com múltiplas sessões e netos
    let manager = SessionManager::new();
    let mut pgids = Vec::new();
    for i in 1..=3 {
        let id = SessionId::new(format!("sess-killall-{i}")).unwrap();
        let spec = base_spec(
            dir.path(),
            "sh",
            &["-c", "sleep 100 & sleep 100 & echo READY; wait"],
        );
        let sess = manager.spawn(id, spec).unwrap();
        assert!(sess.wait_for_ring(Duration::from_secs(3), |b| {
            String::from_utf8_lossy(b).contains("READY")
        }));
        pgids.push(sess.pid());
    }
    assert_eq!(manager.len(), 3);

    manager.kill_all();
    assert!(manager.is_empty());
    for pgid in pgids {
        assert!(
            process_group_empty(pgid),
            "kill_all deixou processo órfão no grupo {pgid}"
        );
    }

    // 2. Teste de Drop do SessionManager com múltiplas sessões abertas
    let drop_pgids = {
        let mgr_drop = SessionManager::new();
        let mut ids = Vec::new();
        for i in 1..=3 {
            let id = SessionId::new(format!("sess-drop-{i}")).unwrap();
            let spec = base_spec(
                dir.path(),
                "sh",
                &["-c", "sleep 100 & sleep 100 & echo READY; wait"],
            );
            let sess = mgr_drop.spawn(id, spec).unwrap();
            assert!(sess.wait_for_ring(Duration::from_secs(3), |b| {
                String::from_utf8_lossy(b).contains("READY")
            }));
            ids.push(sess.pid());
        }
        ids
    };

    for pgid in drop_pgids {
        assert!(
            process_group_empty(pgid),
            "Drop do SessionManager deixou processo órfão no grupo {pgid}"
        );
    }
}

/// Teste real com o harness `claude` (critério X1 / TASK-A3 #5).
///
/// Sobe `claude --tools ""` em `PtySession` com ambiente explícito mínimo
/// (`HOME`, `PATH`, `TERM`, `USER` quando definido — sem herdar o restante do ambiente),
/// aguarda o prompt interativo pela tela (`ScreenView`), confirma o texto e encerra sem órfãos.
///
/// Execute manualmente:
/// `cargo test -p octryx-pty real_harness_claude_starts_with_minimal_env_and_exits_cleanly -- --ignored --nocapture`
#[test]
#[ignore = "requer harness claude instalado e autenticado localmente"]
fn real_harness_claude_starts_with_minimal_env_and_exits_cleanly() {
    let cwd = std::env::current_dir().unwrap();
    let mut env = vec![
        ("TERM".to_string(), "xterm-256color".to_string()),
        (
            "PATH".to_string(),
            std::env::var("PATH").expect("PATH disponível"),
        ),
        (
            "HOME".to_string(),
            std::env::var("HOME").expect("HOME disponível para credenciais locais"),
        ),
    ];
    if let Ok(user) = std::env::var("USER") {
        env.push(("USER".to_string(), user));
    }

    let session = PtySession::spawn(SpawnSpec {
        program: "claude".to_string(),
        args: vec!["--tools".to_string(), String::new()],
        cwd,
        env,
        cols: 100,
        rows: 30,
        raw_log: None,
        ring_capacity: 64 * 1024,
    })
    .expect("spawn do claude deve funcionar");

    let pgid = session.pid();
    let appeared = session.wait_for_screen(Duration::from_secs(25), |screen| {
        let text = screen.text();
        text.contains("Claude Code") && text.contains('❯')
    });
    let screen = session.screen();
    let text = screen.text();
    assert!(
        appeared,
        "prompt do Claude Code não apareceu na tela dentro do prazo; dimensões: {:?}",
        screen.size()
    );
    assert!(text.contains("Claude Code"));
    assert!(text.contains('❯'));

    session.terminate(Duration::from_millis(500));
    assert!(
        process_group_empty(pgid),
        "processos órfãos do harness real ainda ativos no grupo {pgid}"
    );
}

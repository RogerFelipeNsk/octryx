use std::fs;
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::kill as signal_process;
use nix::unistd::Pid;
use octryx_pty::{PtySession, SpawnSpec};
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
        ring_capacity: 16 * 1024,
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

#[test]
fn explicit_env_omits_inherited_vars_and_respects_cwd() {
    let dir = TempDir::new().unwrap();
    let expected_cwd = fs::canonicalize(dir.path()).unwrap();

    // Ambiente explícito SEM HOME/USER e sem PATH do pai, apenas variável própria.
    let spec = SpawnSpec {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "/usr/bin/env; echo CWD=$(/bin/pwd -P)".to_string(),
        ],
        cwd: dir.path().to_path_buf(),
        env: vec![("OCTRYX_ONLY".to_string(), "explicit_42".to_string())],
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 8192,
    };

    let session = PtySession::spawn(spec).unwrap();
    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let output = String::from_utf8_lossy(&session.ring_snapshot()).replace("\r\n", "\n");
    assert!(
        output.contains("OCTRYX_ONLY=explicit_42"),
        "variável explícita ausente na saída:\n{output}"
    );
    assert!(
        !output.contains("HOME="),
        "variável HOME herdada vazou para o filho:\n{output}"
    );
    assert!(
        !output.contains("USER="),
        "variável USER herdada vazou para o filho:\n{output}"
    );
    assert!(
        !output.contains("PATH="),
        "variável PATH herdada vazou para o filho:\n{output}"
    );
    assert!(
        output.contains(&format!("CWD={}", expected_cwd.display())),
        "cwd incorreto na saída (esperado {}):\n{output}",
        expected_cwd.display()
    );
}

#[test]
fn shell_env_uses_neutral_default_and_respects_plan_override() {
    let dir = TempDir::new().unwrap();

    // 1. Sem SHELL no SpawnSpec.env -> usa /bin/sh neutro em vez de vazar SHELL do pai
    let spec_default = SpawnSpec {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf 'SHELL=%s\\n' \"$SHELL\"".to_string(),
        ],
        cwd: dir.path().to_path_buf(),
        env: vec![],
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 4096,
    };
    let s1 = PtySession::spawn(spec_default).unwrap();
    assert_eq!(s1.wait(), Some(0));
    assert!(s1.wait_eof(Duration::from_secs(2)));
    let out1 = String::from_utf8_lossy(&s1.ring_snapshot()).into_owned();
    assert!(
        out1.contains("SHELL=/bin/sh"),
        "esperava SHELL=/bin/sh neutro, obteve:\n{out1}"
    );

    // 2. Com SHELL explícito no SpawnSpec.env -> sobrescreve o SHELL do portable-pty
    let spec_override = SpawnSpec {
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf 'SHELL=%s\\n' \"$SHELL\"".to_string(),
        ],
        cwd: dir.path().to_path_buf(),
        env: vec![("SHELL".to_string(), "/custom/octryx-shell".to_string())],
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 4096,
    };
    let s2 = PtySession::spawn(spec_override).unwrap();
    assert_eq!(s2.wait(), Some(0));
    assert!(s2.wait_eof(Duration::from_secs(2)));
    let out2 = String::from_utf8_lossy(&s2.ring_snapshot()).into_owned();
    assert!(
        out2.contains("SHELL=/custom/octryx-shell"),
        "esperava SHELL=/custom/octryx-shell, obteve:\n{out2}"
    );
}

#[test]
fn paste_answers_shell_read_and_wait_returns_exit_code() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &[
            "-c",
            r#"printf "nome? "; read n; printf "ola:%s\n" "$n"; exit 7"#,
        ],
    );

    let session = PtySession::spawn(spec).unwrap();
    assert!(
        session.wait_for_ring(Duration::from_secs(3), |b| {
            String::from_utf8_lossy(b).contains("nome?")
        }),
        "prompt 'nome?' não apareceu"
    );

    session.paste("roger", true).unwrap();

    assert_eq!(session.wait(), Some(7));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let output = String::from_utf8_lossy(&session.ring_snapshot()).into_owned();
    assert!(
        output.contains("ola:") && output.contains("roger"),
        "resposta ao read ausente:\n{output}"
    );
    assert!(
        output.contains("\x1b[200~roger\x1b[201~"),
        "sequência de bracketed paste ausente:\n{output:?}"
    );
}

#[test]
fn paste_without_submit_waits_for_manual_enter() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &["-c", r#"printf "go:"; read v; printf "got:%s\n" "$v""#],
    );

    let session = PtySession::spawn(spec).unwrap();
    assert!(session.wait_for_ring(Duration::from_secs(3), |b| {
        String::from_utf8_lossy(b).contains("go:")
    }));

    session.paste("sem_enter", false).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    assert!(
        session.try_wait().unwrap().is_none(),
        "processo não deveria ter encerrado sem submit"
    );

    session.write(b"\r").unwrap();
    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let output = String::from_utf8_lossy(&session.ring_snapshot()).into_owned();
    assert!(output.contains("got:") && output.contains("sem_enter"));
}

#[test]
fn resize_updates_child_stty_size() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(dir.path(), "sh", &["-c", r#"stty size; read _; stty size"#]);

    let session = PtySession::spawn(spec).unwrap();
    assert!(
        session.wait_for_ring(Duration::from_secs(3), |b| {
            String::from_utf8_lossy(b).contains("24 80")
        }),
        "tamanho inicial 24 80 não apareceu"
    );

    session.resize(110, 35).unwrap();
    assert_eq!(session.size(), (110, 35));
    session.write(b"\r").unwrap();

    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let output = String::from_utf8_lossy(&session.ring_snapshot()).into_owned();
    assert!(
        output.contains("35 110"),
        "tamanho redimensionado 35 110 não apareceu:\n{output}"
    );
}

#[test]
fn terminate_kills_process_group_including_grandchildren() {
    let dir = TempDir::new().unwrap();
    let spec = base_spec(
        dir.path(),
        "sh",
        &["-c", "sleep 100 & sleep 100 & echo READY; wait"],
    );

    let session = PtySession::spawn(spec).unwrap();
    let pgid = session.pid();

    assert!(
        session.wait_for_ring(Duration::from_secs(3), |b| {
            String::from_utf8_lossy(b).contains("READY")
        }),
        "filho não ficou pronto"
    );

    session.terminate(Duration::from_millis(80));
    assert!(
        process_group_empty(pgid),
        "processos órfãos ainda vivos no grupo {pgid}"
    );
    assert!(session.wait_eof(Duration::from_secs(2)));
    assert_eq!(session.wait(), None);
}

#[test]
fn drop_without_terminate_kills_process_group_without_orphans() {
    let dir = TempDir::new().unwrap();
    let pgid = {
        let spec = base_spec(
            dir.path(),
            "sh",
            &["-c", "sleep 100 & sleep 100 & echo READY; wait"],
        );
        let session = PtySession::spawn(spec).unwrap();
        let pgid = session.pid();
        assert!(session.wait_for_ring(Duration::from_secs(3), |b| {
            String::from_utf8_lossy(b).contains("READY")
        }));
        pgid
    };

    assert!(
        process_group_empty(pgid),
        "Drop sem terminate deixou órfãos no grupo {pgid}"
    );
}

#[test]
fn ring_buffer_retains_last_n_bytes_and_raw_log_matches_all_bytes() {
    let dir = TempDir::new().unwrap();
    let raw_log = dir.path().join("logs/raw.log");
    let mut spec = base_spec(
        dir.path(),
        "sh",
        &[
            "-c",
            "i=0; while [ $i -lt 40 ]; do printf 'LINE-%02d-ABCDEFGHIJ\\n' $i; i=$((i+1)); done",
        ],
    );
    spec.raw_log = Some(raw_log.clone());
    spec.ring_capacity = 64;

    let session = PtySession::spawn(spec).unwrap();
    assert_eq!(session.wait(), Some(0));
    assert!(session.wait_eof(Duration::from_secs(2)));

    let raw_bytes = fs::read(&raw_log).unwrap();
    let ring = session.ring_snapshot();

    assert!(
        raw_bytes.len() > 500,
        "esperava mais de 500 bytes no log bruto, obteve {}",
        raw_bytes.len()
    );
    assert_eq!(session.total_bytes_read() as usize, raw_bytes.len());
    assert_eq!(ring.len(), 64);
    assert_eq!(ring.as_slice(), &raw_bytes[raw_bytes.len() - 64..]);
    assert!(
        String::from_utf8_lossy(&raw_bytes).contains("LINE-00-ABCDEFGHIJ")
            && String::from_utf8_lossy(&raw_bytes).contains("LINE-39-ABCDEFGHIJ")
    );
}

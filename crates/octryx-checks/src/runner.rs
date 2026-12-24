//! Execução de comandos de check com timeout e cauda de saída sanitizada.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use octryx_core::api::CheckResult;

use crate::error::ChecksError;
use crate::sensitive::sanitize_text;

/// Prefix opcional para executar um comando de check sob um sandbox do SO.
#[derive(Debug, Clone)]
pub struct CommandWrapper {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub clear_env: bool,
}

/// Executa `command` em `workdir` via `sh -c`, com grupo de processo próprio e `timeout`.
///
/// Não usa laço de polling: aguarda saída do processo via canal com `recv_timeout`.
/// Em caso de timeout, envia `SIGKILL` ao grupo de processos inteiro.
pub fn run_command_with_timeout(
    workdir: &Path,
    command: &str,
    timeout: Duration,
    tail_lines: usize,
) -> Result<CheckResult, ChecksError> {
    run_command_with_timeout_and_pgids(workdir, command, timeout, tail_lines, None)
}

/// Variante de [`run_command_with_timeout`] que registra o PGID ativo para cancelamento externo.
pub fn run_command_with_timeout_and_pgids(
    workdir: &Path,
    command: &str,
    timeout: Duration,
    tail_lines: usize,
    active_pgids: Option<&Mutex<Vec<u32>>>,
) -> Result<CheckResult, ChecksError> {
    run_command_with_timeout_cancellable(workdir, command, timeout, tail_lines, active_pgids, None)
}

/// Variante cancelável de [`run_command_with_timeout`] que registra o PGID ativo e respeita `cancel`.
pub fn run_command_with_timeout_cancellable(
    workdir: &Path,
    command: &str,
    timeout: Duration,
    tail_lines: usize,
    active_pgids: Option<&Mutex<Vec<u32>>>,
    cancel: Option<&AtomicBool>,
) -> Result<CheckResult, ChecksError> {
    run_command_with_timeout_cancellable_and_wrapper(
        workdir,
        command,
        timeout,
        tail_lines,
        active_pgids,
        cancel,
        None,
    )
}

/// Variante cancelável que envolve o shell num comando externo (por exemplo, `sandbox-exec`).
pub fn run_command_with_timeout_cancellable_and_wrapper(
    workdir: &Path,
    command: &str,
    timeout: Duration,
    tail_lines: usize,
    active_pgids: Option<&Mutex<Vec<u32>>>,
    cancel: Option<&AtomicBool>,
    wrapper: Option<&CommandWrapper>,
) -> Result<CheckResult, ChecksError> {
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        return Err(ChecksError::CommandCancelled {
            command: command.to_string(),
        });
    }
    let started = Instant::now();
    let mut cmd = if let Some(wrapper) = wrapper {
        let mut cmd = Command::new(&wrapper.program);
        cmd.args(&wrapper.args)
            .arg("/bin/sh")
            .arg("-c")
            .arg(command);
        if wrapper.clear_env {
            cmd.env_clear();
        }
        cmd.envs(&wrapper.env);
        cmd
    } else {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command);
        cmd
    };
    cmd.current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .process_group(0);

    let mut child = cmd.spawn().map_err(|source| ChecksError::SpawnFailed {
        command: command.to_string(),
        source,
    })?;

    let pid = child.id();
    if let Some(pgids) = active_pgids {
        pgids.lock().expect("active_pgids mutex poisoned").push(pid);
    }
    struct PgidGuard<'a>(u32, Option<&'a Mutex<Vec<u32>>>);
    impl Drop for PgidGuard<'_> {
        fn drop(&mut self) {
            if let Some(pgids) = self.1 {
                pgids
                    .lock()
                    .expect("active_pgids mutex poisoned")
                    .retain(|&p| p != self.0);
            }
        }
    }
    let _pgid_guard = PgidGuard(pid, active_pgids);
    if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
        kill_process_group(pid);
    }
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stdout_handle = thread::spawn(move || read_all(stdout));
    let stderr_handle = thread::spawn(move || read_all(stderr));

    let (wait_tx, wait_rx) = mpsc::sync_channel(1);
    let wait_handle = thread::spawn(move || {
        let res = child.wait();
        let _ = wait_tx.send(res);
    });

    let (status_opt, timed_out) = match wait_rx.recv_timeout(timeout) {
        Ok(wait_res) => {
            let status = wait_res?;
            (Some(status), false)
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            kill_process_group(pid);
            let _ = wait_rx.recv_timeout(Duration::from_secs(2));
            (None, true)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => (None, false),
    };

    let _ = wait_handle.join();
    let stdout_str = stdout_handle.join().unwrap_or_default();
    let stderr_str = stderr_handle.join().unwrap_or_default();

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let combined = combine_output(&stdout_str, &stderr_str);
    let tail = take_tail_lines(&combined, tail_lines);
    let sanitized_tail = sanitize_text(&tail);

    let (ok, exit_code) = match status_opt {
        Some(status) if !timed_out => (status.success(), status.code()),
        _ => (false, None),
    };

    Ok(CheckResult {
        command: command.to_string(),
        ok,
        exit_code,
        duration_ms,
        output_tail: sanitized_tail,
        timed_out,
    })
}

fn read_all<R: Read>(reader: Option<R>) -> String {
    let Some(mut r) = reader else {
        return String::new();
    };
    let mut buf = Vec::new();
    let _ = r.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// Envia `SIGKILL` para o grupo de processos `pgid` sem código `unsafe`.
pub fn kill_process_group(pgid: u32) {
    let kill_bin = if Path::new("/bin/kill").is_file() {
        "/bin/kill"
    } else {
        "kill"
    };
    // Forma POSIX (`-s KILL -- -<pgid>`): o `kill` do procps-ng no Linux lê `-KILL -<pgid>`
    // como duas opções e não mata o grupo; o do macOS aceita as duas formas.
    let _ = Command::new(kill_bin)
        .args(["-s", "KILL", "--", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    let out_trimmed = stdout.trim_end_matches(['\r', '\n']);
    let err_trimmed = stderr.trim_end_matches(['\r', '\n']);
    match (out_trimmed.is_empty(), err_trimmed.is_empty()) {
        (true, true) => String::new(),
        (false, true) => out_trimmed.to_string(),
        (true, false) => err_trimmed.to_string(),
        (false, false) => format!("{out_trimmed}\n{err_trimmed}"),
    }
}

fn take_tail_lines(text: &str, max_lines: usize) -> String {
    if max_lines == 0 || text.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

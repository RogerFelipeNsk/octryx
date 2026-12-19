use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, ExitStatus, MasterPty, PtySize};
use regex::Regex;
use serde_json::json;

use crate::timeline::{TimelineKind, TimelineWriter};

#[derive(Debug)]
pub enum SessionError {
    Io(io::Error),
    Pty(String),
    Timeout(String),
    ExitedEarly { code: Option<u32>, context: String },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "erro de I/O: {err}"),
            Self::Pty(msg) => write!(f, "erro de PTY: {msg}"),
            Self::Timeout(msg) => write!(f, "timeout: {msg}"),
            Self::ExitedEarly { code, context } => {
                write!(
                    f,
                    "processo encerrou antes do esperado (exit={code:?}): {context}"
                )
            }
        }
    }
}

impl std::error::Error for SessionError {}

impl From<io::Error> for SessionError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

pub type OutputCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

#[derive(Clone)]
pub struct SessionConfig {
    pub command: String,
    pub args: Vec<String>,
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    pub raw_log_path: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub on_output: Option<OutputCallback>,
    pub on_eof: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionConfig")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("cols", &self.cols)
            .field("rows", &self.rows)
            .field("scrollback", &self.scrollback)
            .field("raw_log_path", &self.raw_log_path)
            .field("cwd", &self.cwd)
            .finish()
    }
}

struct SharedState {
    parser: vt100::Parser,
    last_output_at: Instant,
    total_bytes: usize,
    eof: bool,
    cols: u16,
    rows: u16,
}

/// Sessão gerenciada em PTY com emulador de terminal `vt100` e limpeza de grupo de processos.
pub struct PtySession {
    master: Box<dyn MasterPty + Send>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Mutex<Option<Box<dyn Child + Send + Sync>>>,
    pgid: Option<u32>,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    reader_handle: Option<JoinHandle<()>>,
    timeline: Option<Arc<TimelineWriter>>,
}

impl PtySession {
    pub fn spawn(
        config: SessionConfig,
        timeline: Option<Arc<TimelineWriter>>,
    ) -> Result<Self, SessionError> {
        let rows_nz = NonZeroU16::new(config.rows)
            .ok_or_else(|| SessionError::Pty("rows deve ser maior que zero".to_string()))?;
        let cols_nz = NonZeroU16::new(config.cols)
            .ok_or_else(|| SessionError::Pty("cols deve ser maior que zero".to_string()))?;

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: config.rows,
                cols: config.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| SessionError::Pty(e.to_string()))?;

        let mut cmd = CommandBuilder::new(&config.command);
        cmd.args(&config.args);
        if let Some(cwd) = &config.cwd {
            cmd.cwd(cwd);
        } else if let Ok(cwd) = std::env::current_dir() {
            cmd.cwd(cwd);
        }
        cmd.env("TERM", "xterm-256color");

        let child = pair.slave.spawn_command(cmd).map_err(|e| {
            SessionError::Pty(format!("falha ao iniciar '{}': {e}", config.command))
        })?;
        drop(pair.slave);

        let pgid = child.process_id();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| SessionError::Pty(e.to_string()))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| SessionError::Pty(e.to_string()))?;

        let mut raw_file: Option<File> = match &config.raw_log_path {
            Some(path) => Some(
                OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(path)?,
            ),
            None => None,
        };

        let shared = Arc::new((
            Mutex::new(SharedState {
                parser: vt100::Parser::new(rows_nz, cols_nz, config.scrollback),
                last_output_at: Instant::now(),
                total_bytes: 0,
                eof: false,
                cols: config.cols,
                rows: config.rows,
            }),
            Condvar::new(),
        ));

        let shared_clone = Arc::clone(&shared);
        let timeline_clone = timeline.clone();
        let on_output = config.on_output.clone();
        let on_eof = config.on_eof.clone();

        let reader_handle = thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        if let Some(file) = raw_file.as_mut() {
                            let _ = file.write_all(chunk);
                            let _ = file.flush();
                        }
                        {
                            let (lock, cvar) = &*shared_clone;
                            if let Ok(mut guard) = lock.lock() {
                                guard.parser.process(chunk);
                                guard.last_output_at = Instant::now();
                                guard.total_bytes += n;
                                cvar.notify_all();
                            }
                        }
                        if let Some(cb) = &on_output {
                            cb(chunk);
                        }
                        if let Some(tl) = &timeline_clone {
                            let preview = String::from_utf8_lossy(chunk);
                            let preview_clipped: String = preview.chars().take(200).collect();
                            let _ = tl.record(
                                TimelineKind::Output,
                                json!({
                                    "bytes": n,
                                    "preview": preview_clipped,
                                }),
                            );
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let (lock, cvar) = &*shared_clone;
            if let Ok(mut guard) = lock.lock() {
                guard.eof = true;
                cvar.notify_all();
            }
            if let Some(cb) = &on_eof {
                cb();
            }
        });

        Ok(Self {
            master: pair.master,
            writer: Mutex::new(writer),
            child: Mutex::new(Some(child)),
            pgid,
            shared,
            reader_handle: Some(reader_handle),
            timeline,
        })
    }

    pub fn send_bytes(&self, bytes: &[u8]) -> Result<(), SessionError> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| SessionError::Pty("writer mutex poisoned".to_string()))?;
        guard.write_all(bytes)?;
        guard.flush()?;
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), SessionError> {
        let rows_nz = NonZeroU16::new(rows)
            .ok_or_else(|| SessionError::Pty("rows deve ser maior que zero".to_string()))?;
        let cols_nz = NonZeroU16::new(cols)
            .ok_or_else(|| SessionError::Pty("cols deve ser maior que zero".to_string()))?;

        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| SessionError::Pty(e.to_string()))?;

        let (lock, cvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .map_err(|_| SessionError::Pty("state mutex poisoned".to_string()))?;
        guard.parser.set_size(rows_nz, cols_nz);
        guard.cols = cols;
        guard.rows = rows;
        cvar.notify_all();
        Ok(())
    }

    #[must_use]
    pub fn screen_text(&self) -> String {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("state mutex poisoned");
        guard.parser.screen().contents()
    }

    /// Retorna estado formatado com sequências ANSI para redesenho completo em um terminal real.
    #[must_use]
    pub fn screen_state_formatted(&self) -> String {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("state mutex poisoned");
        guard.parser.screen().state_formatted()
    }

    #[must_use]
    pub fn screen_size(&self) -> (u16, u16) {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("state mutex poisoned");
        (guard.cols, guard.rows)
    }

    #[must_use]
    pub fn cursor_position(&self) -> (u16, u16) {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("state mutex poisoned");
        guard.parser.screen().cursor_position()
    }

    #[must_use]
    pub fn is_eof(&self) -> bool {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("state mutex poisoned");
        guard.eof
    }

    pub fn try_wait(&self) -> Result<Option<ExitStatus>, SessionError> {
        let mut guard = self
            .child
            .lock()
            .map_err(|_| SessionError::Pty("child mutex poisoned".to_string()))?;
        match guard.as_mut() {
            Some(child) => child.try_wait().map_err(SessionError::Io),
            None => Ok(None),
        }
    }

    pub fn wait_idle(&self, idle_ms: u64, timeout_ms: u64) -> Result<(), SessionError> {
        let idle_dur = Duration::from_millis(idle_ms);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let (lock, cvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .map_err(|_| SessionError::Pty("state mutex poisoned".to_string()))?;

        loop {
            let now = Instant::now();
            let elapsed_since_output = now.saturating_duration_since(guard.last_output_at);
            if elapsed_since_output >= idle_dur {
                if let Some(tl) = &self.timeline {
                    let _ = tl.record(
                        TimelineKind::Idle,
                        json!({
                            "idle_ms": idle_ms,
                            "total_bytes": guard.total_bytes,
                        }),
                    );
                }
                return Ok(());
            }

            if now >= deadline {
                return Err(SessionError::Timeout(format!(
                    "wait_idle({idle_ms}ms) excedeu timeout de {timeout_ms}ms"
                )));
            }

            let wait_for = (idle_dur - elapsed_since_output).min(deadline - now);
            let (next_guard, _) = cvar
                .wait_timeout(guard, wait_for)
                .map_err(|_| SessionError::Pty("condvar poisoned".to_string()))?;
            guard = next_guard;
        }
    }

    pub fn wait_text(&self, regex: &Regex, timeout_ms: u64) -> Result<(), SessionError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let (lock, cvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .map_err(|_| SessionError::Pty("state mutex poisoned".to_string()))?;

        loop {
            let text = guard.parser.screen().contents();
            if regex.is_match(&text) {
                return Ok(());
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(SessionError::Timeout(format!(
                    "wait_text('{}') excedeu timeout de {timeout_ms}ms; tela atual:\n{}",
                    regex.as_str(),
                    clip_tail(&text, 600)
                )));
            }

            if guard.eof {
                // Dá uma última checagem e informa saída antecipada sem match.
                return Err(SessionError::ExitedEarly {
                    code: None,
                    context: format!(
                        "wait_text('{}') não encontrou padrão antes do EOF; tela:\n{}",
                        regex.as_str(),
                        clip_tail(&text, 600)
                    ),
                });
            }

            let wait_for = (deadline - now).min(Duration::from_millis(50));
            let (next_guard, _) = cvar
                .wait_timeout(guard, wait_for)
                .map_err(|_| SessionError::Pty("condvar poisoned".to_string()))?;
            guard = next_guard;
        }
    }

    pub fn expect_exit(&self, timeout_ms: u64) -> Result<u32, SessionError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            if let Some(status) = self.try_wait()? {
                let code = status.exit_code();
                if let Some(tl) = &self.timeline {
                    let _ = tl.record(
                        TimelineKind::Exit,
                        json!({
                            "exit_code": code,
                            "success": status.success(),
                        }),
                    );
                }
                return Ok(code);
            }
            if Instant::now() >= deadline {
                return Err(SessionError::Timeout(format!(
                    "expect_exit excedeu timeout de {timeout_ms}ms"
                )));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Encerra o processo filho e todo o seu grupo de processos (sem órfãos).
    pub fn terminate(&mut self) {
        let mut child_guard = match self.child.lock() {
            Ok(g) => g,
            Err(_) => return,
        };

        let Some(mut child) = child_guard.take() else {
            return;
        };

        let already_exited = matches!(child.try_wait(), Ok(Some(_)));

        if let Some(pgid) = self.pgid {
            if pgid > 1 {
                let pgid_i32 = pgid as libc::pid_t;
                // Envia SIGTERM ao grupo inteiro mesmo se o líder acabou de sair,
                // para limpar eventuais filhos em background no mesmo grupo.
                unsafe {
                    libc::killpg(pgid_i32, libc::SIGTERM);
                }
                if !already_exited {
                    let grace_end = Instant::now() + Duration::from_millis(250);
                    while Instant::now() < grace_end {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(15));
                    }
                }
                unsafe {
                    libc::killpg(pgid_i32, libc::SIGKILL);
                }
            }
        }

        if !already_exited {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.terminate();
        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
    }
}

fn clip_tail(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim_end();
    let count = trimmed.chars().count();
    if count <= max_chars {
        trimmed.to_string()
    } else {
        trimmed.chars().skip(count - max_chars).collect()
    }
}

//! Sessão PTY: spawn com ambiente explícito, I/O, bracketed paste, resize,
//! ring buffer, log bruto, emulador `vt100`, extração de OSC, `CSI 6 n`, `attach` e encerramento.

use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::sys::signal::{Signal, killpg};
use nix::unistd::{AccessFlags, Pid, access};
use octryx_core::OscSequence;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tracing::{debug, warn};

use crate::attach::AttachHandle;
use crate::emulator::{ScreenSnapshot, TerminalEmulator};
use crate::error::PtyError;
use crate::osc::{Csi6nDetector, OscExtractor};
use crate::ring::RingBuffer;

const DEFAULT_DROP_GRACE: Duration = Duration::from_millis(200);
const WAIT_POLL_INTERVAL: Duration = Duration::from_millis(10);
const EXIT_REAP_AFTER_EOF_TIMEOUT: Duration = Duration::from_millis(500);

/// Especificação para iniciar um processo filho dentro de um PTY gerenciado.
#[derive(Debug, Clone)]
pub struct SpawnSpec {
    /// Programa a executar (nome no `PATH` ou caminho absoluto/relativo).
    pub program: String,
    /// Argumentos passados ao programa.
    pub args: Vec<String>,
    /// Diretório de trabalho obrigatório do processo filho.
    pub cwd: PathBuf,
    /// Ambiente explícito do processo filho (substitui o ambiente herdado).
    pub env: Vec<(String, String)>,
    /// Largura inicial do PTY em colunas.
    pub cols: u16,
    /// Altura inicial do PTY em linhas.
    pub rows: u16,
    /// Caminho opcional para gravar todos os bytes crus lidos do PTY.
    pub raw_log: Option<PathBuf>,
    /// Capacidade em bytes do ring buffer em memória.
    pub ring_capacity: usize,
}

/// Callback invocado quando bytes brutos são lidos do PTY.
pub type OutputCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;
/// Callback invocado quando uma sequência OSC completa é extraída.
pub type OscCallback = Arc<dyn Fn(OscSequence) + Send + Sync>;
/// Callback invocado quando a sessão encerra.
pub type ExitCallback = Arc<dyn Fn(Option<i32>) + Send + Sync>;
/// Callback invocado quando muda a quantidade de clientes conectados via `attach`.
pub type ClientsCallback = Arc<dyn Fn(usize) + Send + Sync>;

/// Callbacks opcionais registrados no spawn da sessão para evitar perda de eventos iniciais.
#[derive(Clone, Default)]
pub struct SessionCallbacks {
    /// Chamado a cada bloco de bytes lido do PTY.
    pub on_output: Option<OutputCallback>,
    /// Chamado sempre que uma sequência OSC completa é extraída do fluxo de saída.
    pub on_osc: Option<OscCallback>,
    /// Chamado uma única vez quando a sessão encerra e o código de saída é conhecido.
    pub on_exit: Option<ExitCallback>,
    /// Chamado quando um cliente `attach` conecta ou desconecta, com o total atual.
    pub on_clients_changed: Option<ClientsCallback>,
    /// Estado inicial simulado de cliente conectado (suprime resposta automática a `CSI 6 n`).
    pub initial_client_connected: bool,
}

pub(crate) enum ChildState {
    Running(Box<dyn Child + Send + Sync>),
    Exited(Option<i32>),
}

pub(crate) struct AttachSubscriber {
    pub(crate) id: u64,
    pub(crate) size: (u16, u16),
    pub(crate) tx: mpsc::Sender<Vec<u8>>,
}

pub(crate) struct SharedState {
    pub(crate) ring: RingBuffer,
    pub(crate) emulator: TerminalEmulator,
    pub(crate) osc: OscExtractor,
    pub(crate) csi6n: Csi6nDetector,
    pub(crate) osc_subscribers: Vec<mpsc::Sender<OscSequence>>,
    pub(crate) subscribers: Vec<AttachSubscriber>,
    pub(crate) on_clients_changed: Option<ClientsCallback>,
    pub(crate) focused_client: Option<u64>,
    pub(crate) next_client_id: u64,
    pub(crate) simulated_client_connected: bool,
    pub(crate) eof: bool,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
}

/// Processo filho gerenciado em pseudo-terminal, com emulador, extrator OSC, assinantes e grupo próprio.
pub struct PtySession {
    pid: u32,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Arc<Mutex<ChildState>>,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    terminated: AtomicBool,
    reader_handle: Option<JoinHandle<()>>,
}

impl PtySession {
    /// Inicia o processo especificado num PTY novo, com ambiente explícito e sessão/grupo próprios.
    pub fn spawn(spec: SpawnSpec) -> Result<Self, PtyError> {
        Self::spawn_with_callbacks(spec, SessionCallbacks::default())
    }

    /// Inicia a sessão registrando callbacks antes da thread leitora começar a consumir o PTY.
    pub fn spawn_with_callbacks(
        spec: SpawnSpec,
        callbacks: SessionCallbacks,
    ) -> Result<Self, PtyError> {
        if spec.cols == 0 || spec.rows == 0 {
            return Err(PtyError::InvalidSize {
                cols: spec.cols,
                rows: spec.rows,
            });
        }
        if !spec.cwd.is_dir() {
            return Err(PtyError::InvalidCwd(spec.cwd));
        }

        let emulator = TerminalEmulator::new(spec.cols, spec.rows)?;

        let mut raw_file = match &spec.raw_log {
            Some(path) => {
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent)?;
                }
                Some(
                    OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .open(path)?,
                )
            }
            None => None,
        };

        let resolved_program = resolve_program_if_no_path(&spec.program, &spec.env);

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: spec.rows,
                cols: spec.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PtyError::Pty(e.to_string()))?;

        let mut cmd = CommandBuilder::new(&resolved_program);
        cmd.args(&spec.args);
        cmd.cwd(&spec.cwd);
        cmd.env_clear();
        if !spec.env.iter().any(|(key, _)| key == "SHELL") {
            // portable-pty injeta o SHELL do processo pai quando SHELL está ausente;
            // definimos um valor neutro para manter o ambiente controlado (F3).
            cmd.env("SHELL", "/bin/sh");
        }
        for (key, value) in &spec.env {
            cmd.env(key, value);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| PtyError::Pty(format!("falha ao iniciar '{}': {e}", spec.program)))?;
        drop(pair.slave);

        let pid = child.process_id().ok_or_else(|| {
            PtyError::Pty("processo iniciado sem PID retornado pelo sistema".to_string())
        })?;

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| PtyError::Pty(e.to_string()))?;
        let writer = Arc::new(Mutex::new(
            pair.master
                .take_writer()
                .map_err(|e| PtyError::Pty(e.to_string()))?,
        ));
        let master = Arc::new(Mutex::new(pair.master));
        let child_arc = Arc::new(Mutex::new(ChildState::Running(child)));

        let shared = Arc::new((
            Mutex::new(SharedState {
                ring: RingBuffer::new(spec.ring_capacity),
                emulator,
                osc: OscExtractor::new(),
                csi6n: Csi6nDetector::new(),
                osc_subscribers: Vec::new(),
                subscribers: Vec::new(),
                on_clients_changed: callbacks.on_clients_changed.clone(),
                focused_client: None,
                next_client_id: 1,
                simulated_client_connected: callbacks.initial_client_connected,
                eof: false,
                cols: spec.cols,
                rows: spec.rows,
            }),
            Condvar::new(),
        ));

        let shared_clone = Arc::clone(&shared);
        let writer_clone = Arc::clone(&writer);
        let child_clone = Arc::clone(&child_arc);
        let reader_handle = thread::spawn(move || {
            reader_loop(
                &mut *reader,
                raw_file.as_mut(),
                &shared_clone,
                &writer_clone,
                &child_clone,
                &callbacks,
            );
        });

        debug!(pid, program = %spec.program, cols = spec.cols, rows = spec.rows, "sessão PTY iniciada");

        Ok(Self {
            pid,
            master,
            writer,
            child: child_arc,
            shared,
            terminated: AtomicBool::new(false),
            reader_handle: Some(reader_handle),
        })
    }

    /// PID do processo líder da sessão (que também é o PGID do grupo).
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Dimensões atuais `(cols, rows)` do PTY.
    #[must_use]
    pub fn size(&self) -> (u16, u16) {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        (guard.cols, guard.rows)
    }

    /// Snapshot atual da tela do emulador, implementando [`octryx_core::ScreenView`].
    #[must_use]
    pub fn screen(&self) -> ScreenSnapshot {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        guard.emulator.screen()
    }

    /// Bytes ANSI para redesenhar a tela atual em um terminal limpo.
    #[must_use]
    pub fn redraw_bytes(&self) -> Vec<u8> {
        self.screen().redraw_bytes()
    }

    /// Conecta um novo cliente à sessão, retornando bytes de redesenho iniciais e fluxo ao vivo.
    ///
    /// Se ainda não houver cliente em foco, este cliente assume o foco inicial e redimensiona
    /// o PTY para `client_size` antes de capturar o snapshot de redesenho.
    pub fn attach(&self, client_size: (u16, u16)) -> Result<AttachHandle, PtyError> {
        let (cols, rows) = client_size;
        if cols == 0 || rows == 0 {
            return Err(PtyError::InvalidSize { cols, rows });
        }

        let need_initial_focus_resize = {
            let (lock, _) = &*self.shared;
            let guard = lock
                .lock()
                .map_err(|_| PtyError::Pty("shared mutex poisoned".to_string()))?;
            guard.focused_client.is_none() && (guard.cols != cols || guard.rows != rows)
        };

        if need_initial_focus_resize {
            let master_guard = self
                .master
                .lock()
                .map_err(|_| PtyError::Pty("master mutex poisoned".to_string()))?;
            master_guard
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| PtyError::Pty(e.to_string()))?;
        }

        let (tx, rx) = mpsc::channel();
        let (client_id, initial_redraw, clients_cb, client_count) = {
            let (lock, cvar) = &*self.shared;
            let mut guard = lock
                .lock()
                .map_err(|_| PtyError::Pty("shared mutex poisoned".to_string()))?;

            let client_id = guard.next_client_id;
            guard.next_client_id += 1;

            if guard.focused_client.is_none() {
                guard.focused_client = Some(client_id);
                if guard.cols != cols || guard.rows != rows {
                    guard.emulator.resize(cols, rows)?;
                    guard.cols = cols;
                    guard.rows = rows;
                    cvar.notify_all();
                }
            }

            guard.subscribers.push(AttachSubscriber {
                id: client_id,
                size: client_size,
                tx,
            });

            let redraw = guard.emulator.redraw_bytes();
            (
                client_id,
                redraw,
                guard.on_clients_changed.clone(),
                guard.subscribers.len(),
            )
        };

        if let Some(cb) = clients_cb {
            cb(client_count);
        }

        Ok(AttachHandle::new(
            client_id,
            client_size,
            initial_redraw,
            rx,
            Arc::clone(&self.shared),
            Arc::clone(&self.master),
            Arc::clone(&self.writer),
        ))
    }

    /// Quantidade de clientes conectados atualmente via `attach`.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        guard.subscribers.len()
    }

    /// Assina o fluxo de sequências OSC extraídas desta sessão.
    #[must_use]
    pub fn subscribe_osc(&self) -> mpsc::Receiver<OscSequence> {
        let (tx, rx) = mpsc::channel();
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().expect("shared mutex poisoned");
        guard.osc_subscribers.push(tx);
        rx
    }

    /// Define se há cliente conectado simulado (suprime resposta automática a `CSI 6 n`).
    #[doc(hidden)]
    pub fn set_simulated_client_connected(&self, connected: bool) {
        let (lock, _) = &*self.shared;
        let mut guard = lock.lock().expect("shared mutex poisoned");
        guard.simulated_client_connected = connected;
    }

    /// Indica se há algum cliente conectado atualmente à sessão (real ou simulado).
    #[must_use]
    pub fn has_connected_client(&self) -> bool {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        guard.simulated_client_connected || !guard.subscribers.is_empty()
    }

    /// Escreve bytes brutos diretamente na entrada do PTY.
    pub fn write(&self, bytes: &[u8]) -> Result<(), PtyError> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| PtyError::Pty("writer mutex poisoned".to_string()))?;
        guard.write_all(bytes)?;
        guard.flush()?;
        Ok(())
    }

    /// Envia texto envolvido em *bracketed paste* (`ESC[200~ ... ESC[201~`) e, se `submit`, `\r`.
    pub fn paste(&self, text: &str, submit: bool) -> Result<(), PtyError> {
        let extra = if submit { 13 } else { 12 };
        let mut payload = Vec::with_capacity(text.len() + extra);
        payload.extend_from_slice(b"\x1b[200~");
        payload.extend_from_slice(text.as_bytes());
        payload.extend_from_slice(b"\x1b[201~");
        if submit {
            payload.push(b'\r');
        }
        self.write(&payload)
    }

    /// Redimensiona o PTY e o emulador para `(cols, rows)`.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError> {
        if cols == 0 || rows == 0 {
            return Err(PtyError::InvalidSize { cols, rows });
        }

        {
            let master = self
                .master
                .lock()
                .map_err(|_| PtyError::Pty("master mutex poisoned".to_string()))?;
            master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| PtyError::Pty(e.to_string()))?;
        }

        let (lock, cvar) = &*self.shared;
        let mut guard = lock
            .lock()
            .map_err(|_| PtyError::Pty("shared mutex poisoned".to_string()))?;
        guard.emulator.resize(cols, rows)?;
        guard.cols = cols;
        guard.rows = rows;
        cvar.notify_all();
        Ok(())
    }

    /// Verifica sem bloquear se o processo já terminou, retornando `Some(exit_code)`.
    pub fn try_wait(&self) -> Result<Option<Option<i32>>, PtyError> {
        try_wait_child(&self.child)
    }

    /// Aguarda o encerramento do processo líder e retorna o código de saída (`None` se encerrado por sinal).
    pub fn wait(&self) -> Option<i32> {
        loop {
            if let Ok(Some(code)) = self.try_wait() {
                return code;
            }
            let (lock, cvar) = &*self.shared;
            let guard = lock.lock().expect("shared mutex poisoned");
            let _ = cvar.wait_timeout(guard, WAIT_POLL_INTERVAL);
        }
    }

    /// Encerra o grupo de processos enviando `SIGTERM`, aguardando até `grace` e enviando `SIGKILL` em seguida.
    pub fn terminate(&self, grace: Duration) {
        self.terminated.store(true, Ordering::SeqCst);

        let pgid_i32 = i32::try_from(self.pid).ok().filter(|&p| p > 1);
        let already_exited = matches!(self.try_wait(), Ok(Some(_)));

        if let Some(pgid) = pgid_i32 {
            // Envia SIGTERM ao grupo inteiro mesmo se o líder já tiver saído,
            // pois processos netos podem continuar ativos no mesmo grupo.
            send_signal_pgid(pgid, Signal::SIGTERM);

            if !already_exited && !grace.is_zero() {
                let deadline = Instant::now() + grace;
                while Instant::now() < deadline {
                    if matches!(self.try_wait(), Ok(Some(_))) {
                        break;
                    }
                    thread::sleep(WAIT_POLL_INTERVAL.min(grace));
                }
            }

            // Garante que líder resistente e quaisquer netos no grupo sejam encerrados.
            send_signal_pgid(pgid, Signal::SIGKILL);
        }

        if let Ok(mut guard) = self.child.lock()
            && let ChildState::Running(child) = &mut *guard
        {
            if let Ok(Some(status)) = child.try_wait() {
                *guard = ChildState::Exited(exit_status_to_code(&status));
            } else {
                let _ = child.kill();
                let code = child.wait().ok().and_then(|s| exit_status_to_code(&s));
                *guard = ChildState::Exited(code);
            }
        }

        let (_, cvar) = &*self.shared;
        cvar.notify_all();
    }

    /// Retorna uma cópia dos últimos bytes retidos no ring buffer.
    #[must_use]
    pub fn ring_snapshot(&self) -> Vec<u8> {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        guard.ring.snapshot()
    }

    /// Total de bytes lidos do PTY até o momento.
    #[must_use]
    pub fn total_bytes_read(&self) -> u64 {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        guard.ring.total_written()
    }

    /// Indica se a thread leitora já recebeu EOF do PTY.
    #[must_use]
    pub fn is_eof(&self) -> bool {
        let (lock, _) = &*self.shared;
        let guard = lock.lock().expect("shared mutex poisoned");
        guard.eof
    }

    /// Aguarda até que o ring buffer satisfaça `predicate` ou o prazo `timeout` expire.
    pub fn wait_for_ring<F>(&self, timeout: Duration, predicate: F) -> bool
    where
        F: Fn(&[u8]) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().expect("shared mutex poisoned");

        loop {
            let snap = guard.ring.snapshot();
            if predicate(&snap) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline || guard.eof {
                return false;
            }
            let (next_guard, _) = cvar
                .wait_timeout(guard, deadline - now)
                .expect("shared mutex poisoned");
            guard = next_guard;
        }
    }

    /// Aguarda até que a tela do emulador satisfaça `predicate` ou o prazo `timeout` expire.
    pub fn wait_for_screen<F>(&self, timeout: Duration, predicate: F) -> bool
    where
        F: Fn(&ScreenSnapshot) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().expect("shared mutex poisoned");

        loop {
            let snap = guard.emulator.screen();
            if predicate(&snap) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline || guard.eof {
                return false;
            }
            let (next_guard, _) = cvar
                .wait_timeout(guard, deadline - now)
                .expect("shared mutex poisoned");
            guard = next_guard;
        }
    }

    /// Aguarda até que a thread leitora atinja EOF ou `timeout` expire.
    pub fn wait_eof(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.shared;
        let mut guard = lock.lock().expect("shared mutex poisoned");

        while !guard.eof {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (next_guard, _) = cvar
                .wait_timeout(guard, deadline - now)
                .expect("shared mutex poisoned");
            guard = next_guard;
        }
        true
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if !self.terminated.load(Ordering::SeqCst) {
            self.terminate(DEFAULT_DROP_GRACE);
        } else if let Some(pgid) = i32::try_from(self.pid).ok().filter(|&p| p > 1) {
            send_signal_pgid(pgid, Signal::SIGKILL);
        }

        if let Some(handle) = self.reader_handle.take() {
            let _ = handle.join();
        }
    }
}

fn try_wait_child(child: &Mutex<ChildState>) -> Result<Option<Option<i32>>, PtyError> {
    let mut guard = child
        .lock()
        .map_err(|_| PtyError::Pty("child mutex poisoned".to_string()))?;
    match &mut *guard {
        ChildState::Exited(code) => Ok(Some(*code)),
        ChildState::Running(proc_child) => match proc_child.try_wait()? {
            Some(status) => {
                let code = exit_status_to_code(&status);
                *guard = ChildState::Exited(code);
                Ok(Some(code))
            }
            None => Ok(None),
        },
    }
}

fn resolve_exit_code_after_eof(child: &Mutex<ChildState>) -> Option<i32> {
    let deadline = Instant::now() + EXIT_REAP_AFTER_EOF_TIMEOUT;
    loop {
        if let Ok(Some(code)) = try_wait_child(child) {
            return code;
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn reader_loop(
    reader: &mut dyn Read,
    mut raw_file: Option<&mut File>,
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    writer: &Arc<Mutex<Box<dyn Write + Send>>>,
    child: &Arc<Mutex<ChildState>>,
    callbacks: &SessionCallbacks,
) {
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                let chunk = &buf[..n];
                if let Some(file) = raw_file.as_deref_mut() {
                    if let Err(err) = file.write_all(chunk) {
                        warn!(error = %err, "falha ao gravar log bruto do PTY");
                    } else {
                        let _ = file.flush();
                    }
                }

                let mut osc_events = Vec::new();
                let mut osc_subs = Vec::new();
                let mut client_subs: Vec<(u64, mpsc::Sender<Vec<u8>>)> = Vec::new();
                let mut dsr_replies = Vec::new();

                {
                    let (lock, cvar) = &**shared;
                    if let Ok(mut guard) = lock.lock() {
                        guard.ring.push(chunk);
                        let has_client =
                            guard.simulated_client_connected || !guard.subscribers.is_empty();
                        let mut processed_until = 0;

                        for (idx, &byte) in chunk.iter().enumerate() {
                            if let Some(seq) = guard.osc.feed_byte(byte) {
                                osc_events.push(seq);
                            }
                            if guard.osc.is_inside_osc() {
                                guard.csi6n.reset();
                            } else if guard.csi6n.feed_byte(byte) {
                                guard.emulator.process(&chunk[processed_until..=idx]);
                                processed_until = idx + 1;
                                if !has_client {
                                    let (row, col) = guard.emulator.cursor();
                                    dsr_replies.push((row + 1, col + 1));
                                }
                            }
                        }
                        if processed_until < chunk.len() {
                            guard.emulator.process(&chunk[processed_until..]);
                        }

                        if !osc_events.is_empty() && !guard.osc_subscribers.is_empty() {
                            osc_subs = guard.osc_subscribers.clone();
                        }
                        if !guard.subscribers.is_empty() {
                            client_subs = guard
                                .subscribers
                                .iter()
                                .map(|s| (s.id, s.tx.clone()))
                                .collect();
                        }
                        cvar.notify_all();
                    }
                }

                if !client_subs.is_empty() {
                    let payload = chunk.to_vec();
                    let mut dead_ids = Vec::new();
                    for (id, tx) in client_subs {
                        if tx.send(payload.clone()).is_err() {
                            dead_ids.push(id);
                        }
                    }
                    if !dead_ids.is_empty() {
                        let (lock, _) = &**shared;
                        if let Ok(mut guard) = lock.lock() {
                            guard.subscribers.retain(|s| !dead_ids.contains(&s.id));
                            if let Some(focused) = guard.focused_client
                                && dead_ids.contains(&focused)
                            {
                                guard.focused_client = None;
                            }
                        }
                    }
                }

                if let Some(cb) = &callbacks.on_output {
                    cb(chunk);
                }

                for seq in osc_events {
                    if let Some(cb) = &callbacks.on_osc {
                        cb(seq.clone());
                    }
                    osc_subs.retain(|tx| tx.send(seq.clone()).is_ok());
                }

                if !dsr_replies.is_empty()
                    && let Ok(mut w) = writer.lock()
                {
                    for (row, col) in dsr_replies {
                        let reply = format!("\x1b[{row};{col}R");
                        if let Err(err) = w.write_all(reply.as_bytes()) {
                            warn!(error = %err, "falha ao responder CSI 6 n no PTY");
                            break;
                        }
                    }
                    let _ = w.flush();
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    let (lock, cvar) = &**shared;
    if let Ok(mut guard) = lock.lock() {
        guard.eof = true;
        cvar.notify_all();
    }

    if let Some(cb) = &callbacks.on_exit {
        let code = resolve_exit_code_after_eof(child);
        cb(code);
    }
}

pub(crate) fn send_signal_pgid(pgid: i32, signal: Signal) {
    if let Err(err) = killpg(Pid::from_raw(pgid), signal)
        && err != Errno::ESRCH
    {
        warn!(pgid, ?signal, error = %err, "falha ao sinalizar grupo de processos");
    }
}

fn exit_status_to_code(status: &portable_pty::ExitStatus) -> Option<i32> {
    if status.signal().is_some() {
        None
    } else {
        i32::try_from(status.exit_code()).ok()
    }
}

/// Se o ambiente explícito não definir `PATH` e `program` for um nome simples (sem separador),
/// resolve o executável no `PATH` do processo atual sem vazar `PATH` para o filho.
fn resolve_program_if_no_path(program: &str, env_vars: &[(String, String)]) -> String {
    let path_in_spec = env_vars.iter().any(|(k, _)| k == "PATH");
    if path_in_spec || Path::new(program).components().count() > 1 {
        return program.to_string();
    }
    if let Some(host_path) = env::var_os("PATH") {
        for dir in env::split_paths(&host_path) {
            let candidate = dir.join(program);
            if candidate.is_file() && access(&candidate, AccessFlags::X_OK).is_ok() {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    program.to_string()
}

//! Handle de assinante conectado (`attach`) com redesenho inicial, fluxo ao vivo e política de foco.

use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::Duration;

use portable_pty::{MasterPty, PtySize};

use crate::error::PtyError;
use crate::session::SharedState;

/// Lado de controle de um assinante `attach` (escrita, foco, resize e detach),
/// separável do receptor de saída para uso em loops assíncronos.
pub struct AttachControl {
    client_id: u64,
    client_size: (u16, u16),
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    detached: bool,
}

impl AttachControl {
    /// Identificador único deste cliente conectado.
    #[must_use]
    pub fn client_id(&self) -> u64 {
        self.client_id
    }

    /// Tamanho `(cols, rows)` registrado para este cliente.
    #[must_use]
    pub fn client_size(&self) -> (u16, u16) {
        self.client_size
    }

    /// Torna este cliente o detentor de foco e redimensiona o PTY para o tamanho dele.
    pub fn focus(&self) -> Result<(), PtyError> {
        if self.detached {
            return Err(PtyError::Pty("cliente já desconectado".to_string()));
        }
        let (cols, rows) = self.client_size;
        apply_focus_resize(&self.shared, &self.master, self.client_id, cols, rows)
    }

    /// Atualiza o tamanho deste cliente; se estiver em foco, redimensiona o PTY imediatamente.
    pub fn resize_client(&mut self, cols: u16, rows: u16) -> Result<(), PtyError> {
        if cols == 0 || rows == 0 {
            return Err(PtyError::InvalidSize { cols, rows });
        }
        if self.detached {
            return Err(PtyError::Pty("cliente já desconectado".to_string()));
        }
        self.client_size = (cols, rows);
        let is_focused = {
            let (lock, _) = &*self.shared;
            let mut guard = lock
                .lock()
                .map_err(|_| PtyError::Pty("shared mutex poisoned".to_string()))?;
            if let Some(sub) = guard
                .subscribers
                .iter_mut()
                .find(|s| s.id == self.client_id)
            {
                sub.size = (cols, rows);
            }
            guard.focused_client == Some(self.client_id)
        };
        if is_focused {
            apply_focus_resize(&self.shared, &self.master, self.client_id, cols, rows)?;
        }
        Ok(())
    }

    /// Encaminha bytes brutos digitados pelo cliente para a entrada do PTY.
    pub fn write(&self, bytes: &[u8]) -> Result<(), PtyError> {
        let mut guard = self
            .writer
            .lock()
            .map_err(|_| PtyError::Pty("writer mutex poisoned".to_string()))?;
        guard.write_all(bytes)?;
        guard.flush()?;
        Ok(())
    }

    /// Envia texto via *bracketed paste* para o PTY.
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

    /// Indica se este handle já foi desconectado.
    #[must_use]
    pub fn is_detached(&self) -> bool {
        self.detached
    }

    /// Desconecta explicitamente este cliente da sessão.
    pub fn detach(mut self) {
        self.detach_inner();
    }

    fn detach_inner(&mut self) {
        if self.detached {
            return;
        }
        self.detached = true;
        let (lock, _) = &*self.shared;
        let notify = if let Ok(mut guard) = lock.lock() {
            let before = guard.subscribers.len();
            guard.subscribers.retain(|s| s.id != self.client_id);
            if guard.focused_client == Some(self.client_id) {
                guard.focused_client = None;
            }
            let after = guard.subscribers.len();
            (after != before)
                .then(|| guard.on_clients_changed.clone().map(|cb| (cb, after)))
                .flatten()
        } else {
            None
        };
        if let Some((cb, count)) = notify {
            cb(count);
        }
    }
}

impl Drop for AttachControl {
    fn drop(&mut self) {
        self.detach_inner();
    }
}

/// Representa um cliente conectado à saída e entrada de uma [`crate::PtySession`].
pub struct AttachHandle {
    control: AttachControl,
    initial_redraw: Vec<u8>,
    rx: mpsc::Receiver<Vec<u8>>,
}

impl AttachHandle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        client_id: u64,
        client_size: (u16, u16),
        initial_redraw: Vec<u8>,
        rx: mpsc::Receiver<Vec<u8>>,
        shared: Arc<(Mutex<SharedState>, Condvar)>,
        master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
        writer: Arc<Mutex<Box<dyn Write + Send>>>,
    ) -> Self {
        Self {
            control: AttachControl {
                client_id,
                client_size,
                shared,
                master,
                writer,
                detached: false,
            },
            initial_redraw,
            rx,
        }
    }

    /// Separa o lado de controle, o receptor de bytes ao vivo e o redesenho inicial.
    #[must_use]
    pub fn into_split(self) -> (AttachControl, mpsc::Receiver<Vec<u8>>, Vec<u8>) {
        (self.control, self.rx, self.initial_redraw)
    }

    /// Identificador único deste cliente conectado.
    #[must_use]
    pub fn client_id(&self) -> u64 {
        self.control.client_id()
    }

    /// Tamanho `(cols, rows)` registrado para este cliente.
    #[must_use]
    pub fn client_size(&self) -> (u16, u16) {
        self.control.client_size()
    }

    /// Bytes ANSI de redesenho inicial capturados atomicamente no momento do `attach`.
    #[must_use]
    pub fn initial_redraw(&self) -> &[u8] {
        &self.initial_redraw
    }

    /// Consome e retorna os bytes ANSI de redesenho inicial.
    #[must_use]
    pub fn take_initial_redraw(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.initial_redraw)
    }

    /// Canal de bytes ao vivo emitidos após o snapshot de redesenho inicial.
    #[must_use]
    pub fn receiver(&self) -> &mpsc::Receiver<Vec<u8>> {
        &self.rx
    }

    /// Recebe o próximo bloco de bytes ao vivo (bloqueante).
    pub fn recv(&self) -> Result<Vec<u8>, mpsc::RecvError> {
        self.rx.recv()
    }

    /// Recebe o próximo bloco de bytes ao vivo com prazo máximo.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<Vec<u8>, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// Tenta receber bytes ao vivo sem bloquear.
    pub fn try_recv(&self) -> Result<Vec<u8>, mpsc::TryRecvError> {
        self.rx.try_recv()
    }

    /// Torna este cliente o detentor de foco e redimensiona o PTY para o tamanho dele.
    pub fn focus(&self) -> Result<(), PtyError> {
        self.control.focus()
    }

    /// Atualiza o tamanho deste cliente; se estiver em foco, redimensiona o PTY imediatamente.
    pub fn resize_client(&mut self, cols: u16, rows: u16) -> Result<(), PtyError> {
        self.control.resize_client(cols, rows)
    }

    /// Encaminha bytes brutos digitados pelo cliente para a entrada do PTY.
    pub fn write(&self, bytes: &[u8]) -> Result<(), PtyError> {
        self.control.write(bytes)
    }

    /// Envia texto via *bracketed paste* para o PTY.
    pub fn paste(&self, text: &str, submit: bool) -> Result<(), PtyError> {
        self.control.paste(text, submit)
    }

    /// Indica se este handle já foi desconectado.
    #[must_use]
    pub fn is_detached(&self) -> bool {
        self.control.is_detached()
    }

    /// Desconecta explicitamente este cliente da sessão.
    pub fn detach(self) {
        self.control.detach();
    }
}

pub(crate) fn apply_focus_resize(
    shared: &Arc<(Mutex<SharedState>, Condvar)>,
    master: &Arc<Mutex<Box<dyn MasterPty + Send>>>,
    client_id: u64,
    cols: u16,
    rows: u16,
) -> Result<(), PtyError> {
    if cols == 0 || rows == 0 {
        return Err(PtyError::InvalidSize { cols, rows });
    }

    {
        let master_guard = master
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

    let (lock, cvar) = &**shared;
    let mut guard = lock
        .lock()
        .map_err(|_| PtyError::Pty("shared mutex poisoned".to_string()))?;
    guard.focused_client = Some(client_id);
    if guard.cols != cols || guard.rows != rows {
        guard.emulator.resize(cols, rows)?;
        guard.cols = cols;
        guard.rows = rows;
    }
    cvar.notify_all();
    Ok(())
}

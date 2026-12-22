//! Gerenciador de múltiplas sessões PTY (`SessionId -> PtySession`) e observador desacoplado.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use octryx_core::{OscSequence, SessionId};

use crate::error::PtyError;
use crate::session::{PtySession, SessionCallbacks, SpawnSpec};

const DEFAULT_KILL_GRACE: Duration = Duration::from_millis(200);

/// Observador de eventos do ciclo de vida e fluxo das sessões gerenciadas.
///
/// Mantido sem dependência de `octryx-bus` ou `octryx-adapters` (decisão F2); a ligação
/// com o barramento e detectores acontece na EXEC-004.
pub trait SessionObserver: Send + Sync {
    /// Chamado quando uma sessão é criada e registrada.
    fn on_spawn(&self, _session_id: &SessionId, _pid: u32) {}

    /// Chamado a cada bloco de saída bruta lido do PTY da sessão.
    fn on_output(&self, _session_id: &SessionId, _bytes: &[u8]) {}

    /// Chamado quando uma sequência OSC completa é extraída da saída da sessão.
    fn on_osc(&self, _session_id: &SessionId, _seq: &OscSequence) {}

    /// Chamado quando a sessão encerra e o código de saída (se houver) é resolvido.
    fn on_exit(&self, _session_id: &SessionId, _code: Option<i32>) {}

    /// Chamado quando um cliente `attach` conecta ou desconecta, com o total atual.
    fn on_clients_changed(&self, _session_id: &SessionId, _count: usize) {}
}

/// Registro concorrente de sessões PTY indexadas por [`SessionId`].
pub struct SessionManager {
    sessions: Mutex<BTreeMap<SessionId, Arc<PtySession>>>,
    observer: Option<Arc<dyn SessionObserver>>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    /// Cria um gerenciador sem observador externo.
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(BTreeMap::new()),
            observer: None,
        }
    }

    /// Cria um gerenciador encaminhando eventos de todas as sessões para `observer`.
    #[must_use]
    pub fn with_observer(observer: Arc<dyn SessionObserver>) -> Self {
        Self {
            sessions: Mutex::new(BTreeMap::new()),
            observer: Some(observer),
        }
    }

    /// Inicia e registra uma nova sessão sob `id`.
    pub fn spawn(&self, id: SessionId, spec: SpawnSpec) -> Result<Arc<PtySession>, PtyError> {
        {
            let guard = self
                .sessions
                .lock()
                .map_err(|_| PtyError::Pty("sessions mutex poisoned".to_string()))?;
            if guard.contains_key(&id) {
                return Err(PtyError::SessionAlreadyExists(id));
            }
        }

        let callbacks = if let Some(obs) = &self.observer {
            let obs_out = Arc::clone(obs);
            let id_out = id.clone();
            let obs_osc = Arc::clone(obs);
            let id_osc = id.clone();
            let obs_exit = Arc::clone(obs);
            let id_exit = id.clone();
            let obs_clients = Arc::clone(obs);
            let id_clients = id.clone();

            SessionCallbacks {
                on_output: Some(Arc::new(move |bytes| {
                    obs_out.on_output(&id_out, bytes);
                })),
                on_osc: Some(Arc::new(move |seq| {
                    obs_osc.on_osc(&id_osc, &seq);
                })),
                on_exit: Some(Arc::new(move |code| {
                    obs_exit.on_exit(&id_exit, code);
                })),
                on_clients_changed: Some(Arc::new(move |count| {
                    obs_clients.on_clients_changed(&id_clients, count);
                })),
                initial_client_connected: false,
            }
        } else {
            SessionCallbacks::default()
        };

        let session = Arc::new(PtySession::spawn_with_callbacks(spec, callbacks)?);

        {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| PtyError::Pty("sessions mutex poisoned".to_string()))?;
            if guard.contains_key(&id) {
                drop(guard);
                session.terminate(DEFAULT_KILL_GRACE);
                return Err(PtyError::SessionAlreadyExists(id));
            }
            guard.insert(id.clone(), Arc::clone(&session));
        }

        if let Some(obs) = &self.observer {
            obs.on_spawn(&id, session.pid());
        }

        Ok(session)
    }

    /// Obtém uma referência compartilhada para a sessão registrada, se existir.
    #[must_use]
    pub fn get(&self, id: &SessionId) -> Option<Arc<PtySession>> {
        let guard = self.sessions.lock().ok()?;
        guard.get(id).cloned()
    }

    /// Remove uma sessão do registro sem enviar sinais de encerramento (ex.: após saída natural).
    #[must_use]
    pub fn remove(&self, id: &SessionId) -> Option<Arc<PtySession>> {
        let mut guard = self.sessions.lock().ok()?;
        guard.remove(id)
    }

    /// Lista todas as sessões atualmente registradas, ordenadas por `SessionId`.
    #[must_use]
    pub fn list(&self) -> Vec<(SessionId, Arc<PtySession>)> {
        let Ok(guard) = self.sessions.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .map(|(id, sess)| (id.clone(), Arc::clone(sess)))
            .collect()
    }

    /// Quantidade de sessões registradas no gerenciador.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sessions.lock().map(|g| g.len()).unwrap_or(0)
    }

    /// Indica se não há nenhuma sessão registrada.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Encerra e remove a sessão `id` usando prazo padrão de encerramento gracioso.
    pub fn kill(&self, id: &SessionId) -> Result<(), PtyError> {
        self.kill_with_grace(id, DEFAULT_KILL_GRACE)
    }

    /// Encerra e remove a sessão `id`, aguardando `grace` após `SIGTERM` antes de `SIGKILL`.
    pub fn kill_with_grace(&self, id: &SessionId, grace: Duration) -> Result<(), PtyError> {
        let session = {
            let mut guard = self
                .sessions
                .lock()
                .map_err(|_| PtyError::Pty("sessions mutex poisoned".to_string()))?;
            guard
                .remove(id)
                .ok_or_else(|| PtyError::SessionNotFound(id.clone()))?
        };
        session.terminate(grace);
        Ok(())
    }

    /// Encerra e remove todas as sessões abertas usando prazo padrão.
    pub fn kill_all(&self) {
        self.kill_all_with_grace(DEFAULT_KILL_GRACE);
    }

    /// Encerra e remove todas as sessões abertas, enviando `SIGTERM` em lote antes de `SIGKILL`.
    pub fn kill_all_with_grace(&self, grace: Duration) {
        let drained: Vec<Arc<PtySession>> = {
            let Ok(mut guard) = self.sessions.lock() else {
                return;
            };
            let values = guard.values().cloned().collect();
            guard.clear();
            values
        };

        if drained.is_empty() {
            return;
        }

        // Envia SIGTERM em paralelo para todas as sessões antes de aguardar `grace` uma única vez.
        for sess in &drained {
            if let Ok(pgid) = i32::try_from(sess.pid())
                && pgid > 1
            {
                crate::session::send_signal_pgid(pgid, nix::sys::signal::Signal::SIGTERM);
            }
        }

        if !grace.is_zero() {
            let deadline = std::time::Instant::now() + grace;
            while std::time::Instant::now() < deadline {
                if drained.iter().all(|s| matches!(s.try_wait(), Ok(Some(_)))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10).min(grace));
            }
        }

        for sess in drained {
            sess.terminate(Duration::ZERO);
        }
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.kill_all();
    }
}

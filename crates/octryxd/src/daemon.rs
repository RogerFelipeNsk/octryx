//! Ciclo de vida do daemon `octryxd`: lock, permissões, recuperação e shutdown limpo.

use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use octryx_bus::{BusError, Clock, EventBus, SqliteBus, SystemClock};
use tokio::net::UnixListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::rpc::{ControlContext, handle_connection};
use crate::security::{ConfinementProbe, OsProbe};
use crate::service::CoreService;
use crate::sessions::SessionService;

/// Limite máximo de bytes do caminho de um Unix socket (`sockaddr_un::sun_path` menos NUL).
#[cfg(target_os = "linux")]
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 107;
/// Limite máximo de bytes do caminho de um Unix socket (`sockaddr_un::sun_path` menos NUL no macOS/BSD).
#[cfg(not(target_os = "linux"))]
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

/// Valida que o caminho do socket cabe no limite `SUN_LEN` do sistema operacional.
pub fn validate_socket_path(sock_path: &Path) -> Result<()> {
    let len = sock_path.as_os_str().as_bytes().len();
    if len > MAX_UNIX_SOCKET_PATH_BYTES {
        bail!(
            "caminho do Unix socket '{}' ({len} bytes) excede o limite do sistema de {MAX_UNIX_SOCKET_PATH_BYTES} bytes (SUN_LEN); informe um --data-dir (ou OCTRYX_DATA_DIR) mais curto",
            sock_path.display()
        );
    }
    Ok(())
}

/// Resolve o `data_dir` padrão conforme E13 (`directories::ProjectDirs`).
pub fn default_data_dir() -> Result<PathBuf> {
    let proj = ProjectDirs::from("", "", "octryx")
        .context("não foi possível determinar o diretório de dados padrão do usuário")?;
    Ok(proj.data_local_dir().to_path_buf())
}

/// Opções de inicialização do daemon `octryxd`.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub data_dir: PathBuf,
    pub rebuild_projections: bool,
}

/// Handle para um daemon ativo em execução assíncrona (útil no binário e em testes).
pub struct DaemonHandle {
    socket_path: PathBuf,
    bus: Arc<dyn EventBus>,
    sessions: SessionService,
    shutdown_tx: watch::Sender<bool>,
    task: JoinHandle<Result<()>>,
}

impl DaemonHandle {
    /// Caminho do socket Unix exposto pela Control API.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Acesso ao barramento de eventos em uso pelo daemon.
    #[must_use]
    pub fn bus(&self) -> &Arc<dyn EventBus> {
        &self.bus
    }

    /// Acesso ao `SessionService` do daemon (útil em testes).
    #[doc(hidden)]
    #[must_use]
    pub fn sessions(&self) -> &SessionService {
        &self.sessions
    }

    /// Solicita o encerramento gracioso e aguarda a limpeza completa (incluindo remoção do socket).
    pub async fn shutdown(self) -> Result<()> {
        let _ = self.shutdown_tx.send(true);
        self.task
            .await
            .context("tarefa principal do daemon entrou em pânico")?
    }

    /// Observa o fim da tarefa sem consumir o handle ao cancelar o select.
    pub async fn finished(&mut self) -> Result<()> {
        (&mut self.task)
            .await
            .context("tarefa principal do daemon entrou em pânico")?
    }

    /// Aguarda o encerramento da tarefa principal do daemon sem enviar sinal de shutdown.
    pub async fn wait(self) -> Result<()> {
        self.task
            .await
            .context("tarefa principal do daemon entrou em pânico")?
    }
}

/// Inicializa o daemon em background usando `SqliteBus` e `SystemClock`.
pub async fn start_daemon(config: DaemonConfig) -> Result<DaemonHandle> {
    start_daemon_with_octryx_bin_opt(config, None).await
}

/// Variante de [`start_daemon`] com caminho explícito do binário `octryx` (útil em testes).
#[doc(hidden)]
pub async fn start_daemon_with_octryx_bin(
    config: DaemonConfig,
    octryx_bin: PathBuf,
) -> Result<DaemonHandle> {
    start_daemon_with_octryx_bin_opt(config, Some(octryx_bin)).await
}

/// Variante para teste com a sonda de confinamento injetada (D52). Produção usa [`OsProbe`].
#[doc(hidden)]
pub async fn start_daemon_with_probe_for_test(
    config: DaemonConfig,
    octryx_bin: PathBuf,
    probe: Arc<dyn ConfinementProbe>,
) -> Result<DaemonHandle> {
    start_daemon_with_octryx_bin_probe(config, Some(octryx_bin), probe).await
}

async fn start_daemon_with_octryx_bin_opt(
    config: DaemonConfig,
    octryx_bin: Option<PathBuf>,
) -> Result<DaemonHandle> {
    start_daemon_with_octryx_bin_probe(config, octryx_bin, Arc::new(OsProbe)).await
}

async fn start_daemon_with_octryx_bin_probe(
    config: DaemonConfig,
    octryx_bin: Option<PathBuf>,
    probe: Arc<dyn ConfinementProbe>,
) -> Result<DaemonHandle> {
    let socket_path = config.data_dir.join("octryxd.sock");
    validate_socket_path(&socket_path)?;

    let db_path = config.data_dir.join("octryx.db");
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let bus: Arc<dyn EventBus> = Arc::new(
        SqliteBus::open_with_clock(&db_path, Arc::clone(&clock))
            .with_context(|| format!("falha ao abrir banco '{}'", db_path.display()))?,
    );

    start_daemon_inner(config, bus, clock, octryx_bin, probe).await
}

/// Inicializa o daemon com um `EventBus` e `Clock` explícitos (útil em testes).
pub async fn start_daemon_with_bus(
    config: DaemonConfig,
    bus: Arc<dyn EventBus>,
    clock: Arc<dyn Clock>,
) -> Result<DaemonHandle> {
    start_daemon_inner(config, bus, clock, None, Arc::new(OsProbe)).await
}

async fn start_daemon_inner(
    config: DaemonConfig,
    bus: Arc<dyn EventBus>,
    clock: Arc<dyn Clock>,
    octryx_bin: Option<PathBuf>,
    probe: Arc<dyn ConfinementProbe>,
) -> Result<DaemonHandle> {
    let data_dir = config.data_dir;
    let socket_path = data_dir.join("octryxd.sock");
    validate_socket_path(&socket_path)?;

    fs::create_dir_all(&data_dir)
        .with_context(|| format!("falha ao criar data_dir '{}'", data_dir.display()))?;
    fs::set_permissions(&data_dir, Permissions::from_mode(0o700)).with_context(|| {
        format!(
            "falha ao definir permissão 0700 em data_dir '{}'",
            data_dir.display()
        )
    })?;

    let lock_path = data_dir.join("octryxd.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("falha ao abrir arquivo de lock '{}'", lock_path.display()))?;

    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            bail!(
                "outro daemon octryxd já está rodando em '{}' (lock '{}' ocupado)",
                data_dir.display(),
                lock_path.display()
            );
        }
        Err(TryLockError::Error(err)) => {
            return Err(err)
                .with_context(|| format!("falha ao adquirir lock '{}'", lock_path.display()));
        }
    }

    let replayed = bus
        .recover_task_projections(config.rebuild_projections)
        .await
        .context("falha ao recuperar projeções do log")?;
    let replayed_sessions = bus
        .recover_session_projections(config.rebuild_projections)
        .await
        .context("falha ao recuperar projeção de sessões do log")?;
    tracing::info!(
        replayed,
        replayed_sessions,
        rebuild = config.rebuild_projections,
        "projeções sincronizadas"
    );

    if socket_path.exists() {
        fs::remove_file(&socket_path).with_context(|| {
            format!("falha ao remover socket antigo '{}'", socket_path.display())
        })?;
    }

    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("falha ao abrir Unix socket '{}'", socket_path.display()))?;
    fs::set_permissions(&socket_path, Permissions::from_mode(0o600)).with_context(|| {
        format!(
            "falha ao definir permissão 0600 no socket '{}'",
            socket_path.display()
        )
    })?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let sessions = match octryx_bin {
        Some(bin) => SessionService::with_octryx_bin(
            Arc::clone(&bus),
            Arc::clone(&clock),
            data_dir.clone(),
            bin,
        ),
        None => SessionService::new(Arc::clone(&bus), Arc::clone(&clock), data_dir.clone()),
    };
    sessions.recover_trust_entries().await;
    let reconciled_runs = sessions
        .reconcile_crashed_runs()
        .await
        .context("falha ao reconciliar runs ativas após queda do daemon")?;
    if reconciled_runs > 0 {
        tracing::info!(
            reconciled_runs,
            "runs interrompidas passaram a PAUSED (daemon_crash)"
        );
    }
    let reconciled = sessions
        .reconcile_crashed_sessions()
        .await
        .context("falha ao reconciliar sessões órfãs após reinício")?;
    if reconciled > 0 {
        tracing::info!(
            reconciled,
            "sessões ativas anteriores marcadas como daemon_restart"
        );
    }
    let reconciled_approvals = sessions
        .reconcile_crashed_approvals()
        .await
        .context("falha ao reconciliar aprovações abertas após reinício")?;
    if reconciled_approvals > 0 {
        tracing::info!(
            reconciled_approvals,
            "pedidos de aprovação abertos anteriores marcados como cancelados"
        );
    }
    let cleaned_consumers = sessions
        .cleanup_ended_run_consumers()
        .await
        .context("falha ao limpar consumidores de inbox de runs encerradas")?;
    if cleaned_consumers > 0 {
        tracing::info!(
            cleaned_consumers,
            "consumidores de inbox de runs encerradas removidos"
        );
    }
    let sessions_for_handle = sessions.clone();
    let exe_path = std::env::current_exe().ok();
    #[cfg(unix)]
    let exe_id = exe_path
        .as_deref()
        .and_then(octryx_core::api::executable_identity);
    #[cfg(not(unix))]
    let exe_id = None;
    let daemon_confined = probe.daemon_confined();
    if daemon_confined {
        tracing::warn!(
            "o daemon roda confinado por sandbox (contêiner com no-new-privileges ou outro sandbox): \
             a marca do kernel não distingue agente de humano; vale só a verificação por árvore de processos"
        );
    }
    let ctx = ControlContext {
        admission: Arc::new(tokio::sync::RwLock::new(false)),
        stop_idle: shutdown_tx.clone(),
        service: CoreService::with_clock(Arc::clone(&bus), Arc::clone(&clock))
            .with_data_dir(data_dir.clone()),
        sessions,
        started_at: Instant::now(),
        data_dir: Arc::new(data_dir),
        exe_path,
        exe_id,
        probe,
        daemon_confined,
    };

    let sock_for_cleanup = socket_path.clone();
    let bus_for_loop = Arc::clone(&bus);
    let shutdown_tx_for_loop = shutdown_tx.clone();
    let task = tokio::spawn(async move {
        run_accept_and_scheduler_loop(
            listener,
            sock_for_cleanup,
            lock_file,
            bus_for_loop,
            clock,
            ctx,
            shutdown_tx_for_loop,
            shutdown_rx,
        )
        .await
    });

    Ok(DaemonHandle {
        socket_path,
        bus,
        sessions: sessions_for_handle,
        shutdown_tx,
        task,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_accept_and_scheduler_loop(
    listener: UnixListener,
    socket_path: PathBuf,
    lock_file: File,
    bus: Arc<dyn EventBus>,
    clock: Arc<dyn Clock>,
    ctx: ControlContext,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<()> {
    let mut sched_shutdown = shutdown_rx.clone();
    let sched_bus = Arc::clone(&bus);
    let sched_clock = Arc::clone(&clock);

    let mut scheduler_handle = tokio::spawn(async move {
        let mut pending_rx = sched_bus.subscribe_pending_changes();
        loop {
            if *sched_shutdown.borrow() {
                return Ok(());
            }
            let seen_ver = *pending_rx.borrow_and_update();
            match sched_bus.next_pending_deadline().await {
                Ok(Some(deadline)) => {
                    let now = sched_clock.now();
                    if deadline <= now {
                        if let Err(err) = sched_bus.process_expired().await {
                            if *sched_shutdown.borrow() || matches!(err, BusError::BusClosed) {
                                return Ok(());
                            }
                            tracing::error!(
                                error = %err,
                                "erro fatal ao processar pendências vencidas; encerrando daemon"
                            );
                            return Err(err).context(
                                "erro fatal no agendador ao processar pendências vencidas",
                            );
                        }
                        continue;
                    }
                    if *pending_rx.borrow() != seen_ver {
                        continue;
                    }
                    let wait_dur = (deadline - now).to_std().unwrap_or(Duration::ZERO);
                    tokio::select! {
                        _ = sched_shutdown.changed() => return Ok(()),
                        res = pending_rx.changed() => {
                            if res.is_err() {
                                return Ok(());
                            }
                        }
                        () = tokio::time::sleep(wait_dur) => {
                            if let Err(err) = sched_bus.process_expired().await {
                                if *sched_shutdown.borrow() || matches!(err, BusError::BusClosed) {
                                    return Ok(());
                                }
                                tracing::error!(
                                    error = %err,
                                    "erro fatal ao processar pendências vencidas; encerrando daemon"
                                );
                                return Err(err).context(
                                    "erro fatal no agendador ao processar pendências vencidas",
                                );
                            }
                        }
                    }
                }
                Ok(None) => {
                    if *pending_rx.borrow() != seen_ver {
                        continue;
                    }
                    tokio::select! {
                        _ = sched_shutdown.changed() => return Ok(()),
                        res = pending_rx.changed() => {
                            if res.is_err() {
                                return Ok(());
                            }
                        }
                    }
                }
                Err(err) => {
                    if *sched_shutdown.borrow() || matches!(err, BusError::BusClosed) {
                        return Ok(());
                    }
                    tracing::error!(
                        error = %err,
                        "erro fatal ao consultar próximo prazo pendente; encerrando daemon"
                    );
                    return Err(err).context("erro fatal no agendador ao consultar próximo prazo");
                }
            }
        }
    });

    let mut client_tasks: Vec<JoinHandle<()>> = Vec::new();
    let mut fatal_error: Option<anyhow::Error> = None;
    let mut scheduler_finished = false;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            sched_res = &mut scheduler_handle => {
                scheduler_finished = true;
                let _ = shutdown_tx.send(true);
                match sched_res {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => fatal_error = Some(err),
                    Err(join_err) => {
                        fatal_error = Some(anyhow::anyhow!("agendador de prazos entrou em pânico: {join_err}"));
                    }
                }
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        client_tasks.retain(|h| !h.is_finished());
                        let c_ctx = ctx.clone();
                        let c_shut = shutdown_rx.clone();
                        client_tasks.push(tokio::spawn(async move {
                            handle_connection(stream, c_ctx, c_shut).await;
                        }));
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "erro aceitando conexão no Unix socket");
                    }
                }
            }
        }
    }

    // Remove o socket antes de aguardar os clientes para novas conexões falharem rápido.
    if socket_path.exists() {
        let _ = fs::remove_file(&socket_path);
    }

    // Um cliente pode estar dentro do hook aguardando a fila que shutdown_all fecha.
    ctx.sessions.deny_all_approvals("daemon encerrado").await;
    for handle in client_tasks {
        let _ = handle.await;
    }

    ctx.sessions.shutdown_all().await;

    if !scheduler_finished {
        match scheduler_handle.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if fatal_error.is_none() {
                    fatal_error = Some(err);
                }
            }
            Err(join_err) => {
                if fatal_error.is_none() {
                    fatal_error = Some(anyhow::anyhow!(
                        "agendador de prazos entrou em pânico: {join_err}"
                    ));
                }
            }
        }
    }

    // Um filho entre fork e exec ainda pode ter uma cópia do descritor.
    // Libere o lock antes de concluir shutdown, mesmo se essa cópia existir.
    if let Err(err) = lock_file.unlock() {
        fatal_error.get_or_insert_with(|| anyhow::anyhow!("falha ao liberar lock: {err}"));
    }
    match fatal_error {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_socket_path_enforces_sun_len_limit() {
        let exact_dir = "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES - "/octryxd.sock".len());
        let exact_sock = PathBuf::from(exact_dir).join("octryxd.sock");
        assert_eq!(
            exact_sock.as_os_str().as_bytes().len(),
            MAX_UNIX_SOCKET_PATH_BYTES
        );
        assert!(validate_socket_path(&exact_sock).is_ok());

        let too_long_dir = "a".repeat(MAX_UNIX_SOCKET_PATH_BYTES - "/octryxd.sock".len() + 1);
        let too_long_sock = PathBuf::from(too_long_dir).join("octryxd.sock");
        let err = validate_socket_path(&too_long_sock).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("SUN_LEN"), "mensagem: {msg}");
        assert!(msg.contains("--data-dir"), "mensagem: {msg}");
    }
}

//! Implementação `SqliteBus` do `EventBus` com escritor único em modo WAL (E5, E9, E11).

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Timelike, Utc};
use futures::future::BoxFuture;
use futures::stream::{self, BoxStream};
use octryx_core::api::{
    AgentExitedPayload, AgentHookFailurePayload, AgentSpawnedPayload, AgentStateChangedPayload,
    AgentTurnFailedPayload, SessionInfo,
};
use octryx_core::{
    Event, EventId, SessionId, SessionState, Subject, SubjectFilter, TaskId, TaskState,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::{broadcast, oneshot, watch};

use crate::bus::{
    Delivery, EventBus, ExpiredReport, Published, SequencedEvent, StateUpdate, TransactionResult,
};
use crate::clock::{Clock, SystemClock};
use crate::error::BusError;
use crate::sqlite_consumers::{
    FetchOutcome, handle_ack, handle_count_unread, handle_dismiss_inbox_event,
    handle_ensure_consumer, handle_nak, handle_next_pending_deadline, handle_pending_inbox_events,
    handle_process_expired, handle_remove_consumers, handle_try_fetch_correlated,
    handle_unread_event_ids,
};

const DEFAULT_BROADCAST_CAPACITY: usize = 1024;
const BACKFILL_BATCH_SIZE: usize = 256;
const SCHEMA_VERSION: i64 = 3;

struct BatchResult {
    events: Vec<SequencedEvent>,
    max_seq: Option<u64>,
}

enum DbCommand {
    Publish {
        event: Box<Event>,
        reply: oneshot::Sender<Result<Published, BusError>>,
    },
    Transaction {
        pending: std::collections::BTreeMap<String, Vec<u64>>,
        state_updates: Vec<StateUpdate>,
        events: Vec<Event>,
        reply: oneshot::Sender<Result<TransactionResult, BusError>>,
    },
    List {
        filter: SubjectFilter,
        from_seq: Option<u64>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<SequencedEvent>, BusError>>,
    },
    FetchBatchAfter {
        after_seq: u64,
        limit: usize,
        reply: oneshot::Sender<Result<BatchResult, BusError>>,
    },
    MaxSeq {
        reply: oneshot::Sender<Result<u64, BusError>>,
    },
    GetTaskState {
        task_id: TaskId,
        reply: oneshot::Sender<Result<Option<TaskState>, BusError>>,
    },
    EnsureConsumer {
        name: String,
        filter: SubjectFilter,
        ack_wait: Duration,
        max_deliver: u32,
        reply: oneshot::Sender<Result<(), BusError>>,
    },
    TryFetch {
        consumer: String,
        correlation_id: Option<EventId>,
        max: usize,
        reply: oneshot::Sender<Result<FetchOutcome, BusError>>,
    },
    CountUnread {
        consumer: String,
        reply: oneshot::Sender<Result<u32, BusError>>,
    },
    UnreadEventIds {
        consumer: String,
        reply: oneshot::Sender<Result<Vec<EventId>, BusError>>,
    },
    PendingInboxEvents {
        consumer: String,
        reply: oneshot::Sender<Result<Vec<SequencedEvent>, BusError>>,
    },
    DismissInboxEvent {
        consumer: String,
        seq: u64,
        reply: oneshot::Sender<Result<(), BusError>>,
    },
    RemoveConsumers {
        names: Vec<String>,
        reply: oneshot::Sender<Result<usize, BusError>>,
    },
    GetEventById {
        id: EventId,
        reply: oneshot::Sender<Result<Option<SequencedEvent>, BusError>>,
    },
    Ack {
        consumer: String,
        seq: u64,
        reply: oneshot::Sender<Result<(), BusError>>,
    },
    Nak {
        consumer: String,
        seq: u64,
        delay: Duration,
        reply: oneshot::Sender<Result<(), BusError>>,
    },
    NextPendingDeadline {
        reply: oneshot::Sender<Result<Option<DateTime<Utc>>, BusError>>,
    },
    ProcessExpired {
        reply: oneshot::Sender<Result<ExpiredReport, BusError>>,
    },
    RecoverTaskProjections {
        rebuild: bool,
        reply: oneshot::Sender<Result<usize, BusError>>,
    },
    RecoverSessionProjections {
        rebuild: bool,
        reply: oneshot::Sender<Result<usize, BusError>>,
    },
    GetSession {
        session_id: SessionId,
        reply: oneshot::Sender<Result<Option<SessionInfo>, BusError>>,
    },
    ListSessions {
        include_exited: bool,
        reply: oneshot::Sender<Result<Vec<SessionInfo>, BusError>>,
    },
}

struct SqliteBusInner {
    tx: Option<std_mpsc::Sender<DbCommand>>,
    writer_handle: Option<JoinHandle<()>>,
    broadcast_tx: broadcast::Sender<SequencedEvent>,
    watch_tx: watch::Sender<u64>,
    pending_watch_tx: watch::Sender<u64>,
    clock: Arc<dyn Clock>,
}

impl Drop for SqliteBusInner {
    fn drop(&mut self) {
        // Fecha o canal primeiro para a thread escritora drenar e encerrar.
        self.tx.take();
        if let Some(handle) = self.writer_handle.take() {
            let _ = handle.join();
        }
    }
}

/// Event bus embutido respaldado por SQLite em modo WAL com escritor dedicado.
#[derive(Clone)]
pub struct SqliteBus {
    inner: Arc<SqliteBusInner>,
}

impl SqliteBus {
    /// Abre (ou cria) o banco SQLite no caminho especificado com `SystemClock`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, BusError> {
        Self::open_with_options(path, Arc::new(SystemClock), DEFAULT_BROADCAST_CAPACITY)
    }

    /// Abre o banco SQLite com um `Clock` customizado (útil para testes determinísticos).
    pub fn open_with_clock(
        path: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, BusError> {
        Self::open_with_options(path, clock, DEFAULT_BROADCAST_CAPACITY)
    }

    /// Abre o banco SQLite com `Clock` e capacidade de canal `broadcast` configuráveis.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
        broadcast_capacity: usize,
    ) -> Result<Self, BusError> {
        if let Some(parent) = path.as_ref().parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|err| {
                BusError::InvalidArgument(format!(
                    "falha ao criar diretório pai '{}': {err}",
                    parent.display()
                ))
            })?;
        }

        let conn = Connection::open(path.as_ref())?;
        configure_and_migrate(&conn)?;

        let (cmd_tx, cmd_rx) = std_mpsc::channel::<DbCommand>();
        let (broadcast_tx, _) = broadcast::channel(broadcast_capacity.max(1));
        let (watch_tx, _) = watch::channel(0_u64);
        let (pending_watch_tx, _) = watch::channel(0_u64);

        let bcast = broadcast_tx.clone();
        let watch = watch_tx.clone();
        let pending_watch = pending_watch_tx.clone();
        let writer_clock = Arc::clone(&clock);

        let writer_handle = thread::Builder::new()
            .name("octryx-bus-sqlite".to_string())
            .spawn(move || writer_loop(conn, cmd_rx, bcast, watch, pending_watch, writer_clock))
            .map_err(|err| {
                BusError::InvalidArgument(format!("falha ao iniciar thread SQLite: {err}"))
            })?;

        Ok(Self {
            inner: Arc::new(SqliteBusInner {
                tx: Some(cmd_tx),
                writer_handle: Some(writer_handle),
                broadcast_tx,
                watch_tx,
                pending_watch_tx,
                clock,
            }),
        })
    }

    async fn send_cmd<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<Result<T, BusError>>) -> DbCommand,
    ) -> Result<T, BusError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let tx = self.inner.tx.as_ref().ok_or(BusError::BusClosed)?;
        tx.send(build(reply_tx)).map_err(|_| BusError::BusClosed)?;
        reply_rx.await.map_err(|_| BusError::BusClosed)?
    }
}

fn configure_and_migrate(conn: &Connection) -> Result<(), BusError> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;

    let current_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if current_version < 1 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS events (
               seq      INTEGER PRIMARY KEY AUTOINCREMENT,
               id       TEXT NOT NULL UNIQUE,
               subject  TEXT NOT NULL,
               type     TEXT NOT NULL,
               run_id   TEXT,
               task_id  TEXT,
               source   TEXT NOT NULL,
               ts       TEXT NOT NULL,
               envelope TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_events_subject ON events(subject);
             CREATE INDEX IF NOT EXISTS idx_events_task_id ON events(task_id);

             CREATE TABLE IF NOT EXISTS consumers (
               name         TEXT PRIMARY KEY,
               filter       TEXT NOT NULL,
               ack_wait_ms  INTEGER NOT NULL,
               max_deliver  INTEGER NOT NULL,
               cursor       INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS pending (
               consumer   TEXT NOT NULL,
               seq        INTEGER NOT NULL,
               deliveries INTEGER NOT NULL,
               deadline   TEXT NOT NULL,
               PRIMARY KEY (consumer, seq)
             );
             CREATE INDEX IF NOT EXISTS idx_pending_deadline ON pending(deadline);

             CREATE TABLE IF NOT EXISTS task_state (
               task_id  TEXT PRIMARY KEY,
               revision INTEGER NOT NULL,
               state    TEXT NOT NULL
             );

             CREATE TABLE IF NOT EXISTS projections_meta (
               name   TEXT PRIMARY KEY,
               cursor INTEGER NOT NULL
             );",
        )?;
        tx.pragma_update(None, "user_version", 1)?;
        tx.commit()?;
    }

    if current_version < 2 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
               session_id TEXT PRIMARY KEY,
               started_at TEXT NOT NULL,
               ended_at   TEXT,
               info       TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_sessions_ended_at ON sessions(ended_at);",
        )?;
        tx.pragma_update(None, "user_version", 2)?;
        tx.commit()?;
    }

    if current_version < 3 {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS inbox_deferred (
               consumer TEXT NOT NULL,
               seq      INTEGER NOT NULL,
               PRIMARY KEY (consumer, seq)
             );",
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()?;
    }

    Ok(())
}

fn bump_watch(watch_tx: &watch::Sender<u64>) {
    watch_tx.send_modify(|v| *v = v.wrapping_add(1));
}

fn truncate_micros(ts: DateTime<Utc>) -> DateTime<Utc> {
    let nanos = ts.timestamp_subsec_nanos();
    let truncated = nanos - (nanos % 1_000);
    ts.with_nanosecond(truncated).unwrap_or(ts)
}

fn rewind_watermark(last_processed: &mut Option<DateTime<Utc>>, written_deadline: DateTime<Utc>) {
    let dl = truncate_micros(written_deadline);
    if let Some(mark) = *last_processed
        && dl <= mark
    {
        *last_processed = dl.checked_sub_signed(ChronoDuration::microseconds(1));
    }
}

fn writer_loop(
    mut conn: Connection,
    rx: std_mpsc::Receiver<DbCommand>,
    broadcast_tx: broadcast::Sender<SequencedEvent>,
    watch_tx: watch::Sender<u64>,
    pending_watch_tx: watch::Sender<u64>,
    clock: Arc<dyn Clock>,
) {
    // Marca do último instante processado (truncada em microssegundos, como `format_utc`).
    // Fica só em memória: ao reabrir o banco, entregas antigas voltam a acordar os consumers uma vez.
    let mut last_processed: Option<DateTime<Utc>> = None;
    while let Ok(cmd) = rx.recv() {
        match cmd {
            DbCommand::Publish { event, reply } => {
                let res = handle_publish(&mut conn, *event, &broadcast_tx);
                if matches!(
                    res,
                    Ok(Published {
                        duplicate: false,
                        ..
                    })
                ) {
                    bump_watch(&watch_tx);
                }
                let _ = reply.send(res);
            }
            DbCommand::Transaction {
                pending,
                state_updates,
                events,
                reply,
            } => {
                let transfer = !pending.is_empty();
                let res =
                    handle_transaction(&mut conn, state_updates, events, pending, &broadcast_tx);
                if transfer && res.is_ok() {
                    bump_watch(&pending_watch_tx);
                }
                if let Ok(ref tx_res) = res
                    && tx_res.published.iter().any(|p| !p.duplicate)
                {
                    bump_watch(&watch_tx);
                }
                let _ = reply.send(res);
            }
            DbCommand::List {
                filter,
                from_seq,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_list(&conn, &filter, from_seq, limit));
            }
            DbCommand::FetchBatchAfter {
                after_seq,
                limit,
                reply,
            } => {
                let _ = reply.send(handle_fetch_batch_after(&conn, after_seq, limit));
            }
            DbCommand::MaxSeq { reply } => {
                let _ = reply.send(handle_max_seq(&conn));
            }
            DbCommand::GetTaskState { task_id, reply } => {
                let _ = reply.send(handle_get_task_state(&conn, &task_id));
            }
            DbCommand::EnsureConsumer {
                name,
                filter,
                ack_wait,
                max_deliver,
                reply,
            } => {
                let _ = reply.send(handle_ensure_consumer(
                    &mut conn,
                    &name,
                    &filter,
                    ack_wait,
                    max_deliver,
                ));
            }
            DbCommand::TryFetch {
                consumer,
                correlation_id,
                max,
                reply,
            } => {
                let res = handle_try_fetch_correlated(
                    &mut conn,
                    &consumer,
                    correlation_id,
                    max,
                    clock.now(),
                    &broadcast_tx,
                );
                let res = res.map(|(outcome, emitted_advisory, written_deadline)| {
                    if let Some(dl) = written_deadline {
                        rewind_watermark(&mut last_processed, dl);
                    }
                    if emitted_advisory {
                        bump_watch(&watch_tx);
                    }
                    if !outcome.deliveries.is_empty() || emitted_advisory {
                        bump_watch(&pending_watch_tx);
                    }
                    outcome
                });
                let _ = reply.send(res);
            }
            DbCommand::CountUnread { consumer, reply } => {
                let _ = reply.send(handle_count_unread(&conn, &consumer, clock.now()));
            }
            DbCommand::UnreadEventIds { consumer, reply } => {
                let _ = reply.send(handle_unread_event_ids(&conn, &consumer, clock.now()));
            }
            DbCommand::PendingInboxEvents { consumer, reply } => {
                let _ = reply.send(handle_pending_inbox_events(&conn, &consumer));
            }
            DbCommand::DismissInboxEvent {
                consumer,
                seq,
                reply,
            } => {
                let res = handle_dismiss_inbox_event(&mut conn, &consumer, seq);
                if res.is_ok() {
                    bump_watch(&pending_watch_tx);
                }
                let _ = reply.send(res);
            }
            DbCommand::RemoveConsumers { names, reply } => {
                let res = handle_remove_consumers(&mut conn, &names).map(|(removed, changed)| {
                    if changed {
                        bump_watch(&pending_watch_tx);
                    }
                    removed
                });
                let _ = reply.send(res);
            }
            DbCommand::GetEventById { id, reply } => {
                let _ = reply.send(handle_get_event_by_id(&conn, &id));
            }
            DbCommand::Ack {
                consumer,
                seq,
                reply,
            } => {
                let res = handle_ack(&mut conn, &consumer, seq);
                if res.is_ok() {
                    bump_watch(&pending_watch_tx);
                }
                let _ = reply.send(res);
            }
            DbCommand::Nak {
                consumer,
                seq,
                delay,
                reply,
            } => {
                let res = handle_nak(&mut conn, &consumer, seq, delay, clock.now());
                let res = res.map(|dl| {
                    rewind_watermark(&mut last_processed, dl);
                    bump_watch(&watch_tx);
                    bump_watch(&pending_watch_tx);
                });
                let _ = reply.send(res);
            }
            DbCommand::NextPendingDeadline { reply } => {
                let _ = reply.send(handle_next_pending_deadline(&conn, last_processed));
            }
            DbCommand::ProcessExpired { reply } => {
                let now = clock.now();
                let res = handle_process_expired(&mut conn, now, last_processed, &broadcast_tx);
                let res = res.map(|(report, should_signal)| {
                    let now_trunc = truncate_micros(now);
                    if last_processed.is_none_or(|mark| now_trunc > mark) {
                        last_processed = Some(now_trunc);
                    }
                    if should_signal {
                        bump_watch(&watch_tx);
                        bump_watch(&pending_watch_tx);
                    }
                    report
                });
                let _ = reply.send(res);
            }
            DbCommand::RecoverTaskProjections { rebuild, reply } => {
                let _ = reply.send(handle_recover_task_projections(&mut conn, rebuild));
            }
            DbCommand::RecoverSessionProjections { rebuild, reply } => {
                let _ = reply.send(handle_recover_session_projections(&mut conn, rebuild));
            }
            DbCommand::GetSession { session_id, reply } => {
                let _ = reply.send(handle_get_session(&conn, &session_id));
            }
            DbCommand::ListSessions {
                include_exited,
                reply,
            } => {
                let _ = reply.send(handle_list_sessions(&conn, include_exited));
            }
        }
    }
}

pub(crate) fn insert_event_in_tx(
    tx: &Transaction<'_>,
    event: &Event,
) -> Result<(Published, Option<SequencedEvent>), BusError> {
    let event_id_str = event.id.to_string();
    let existing_seq: Option<i64> = tx
        .query_row(
            "SELECT seq FROM events WHERE id = ?1",
            params![event_id_str],
            |row| row.get(0),
        )
        .optional()?;

    if let Some(seq_i64) = existing_seq {
        let seq = u64::try_from(seq_i64)
            .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
        return Ok((
            Published {
                seq,
                duplicate: true,
            },
            None,
        ));
    }

    let envelope = serde_json::to_string(event)?;
    let ts_utc = format_utc(event.ts);
    tx.execute(
        "INSERT INTO events (id, subject, type, run_id, task_id, source, ts, envelope)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            event_id_str,
            event.subject.as_str(),
            event.event_type.as_str(),
            event.run_id.as_ref().map(ToString::to_string),
            event.task_id.as_ref().map(ToString::to_string),
            event.source.as_str(),
            ts_utc,
            envelope,
        ],
    )?;

    let seq_i64 = tx.last_insert_rowid();
    let seq = u64::try_from(seq_i64)
        .map_err(|_| BusError::InvalidEvent(format!("seq inválido gerado: {seq_i64}")))?;
    Ok((
        Published {
            seq,
            duplicate: false,
        },
        Some(SequencedEvent {
            seq,
            event: event.clone(),
        }),
    ))
}

fn handle_publish(
    conn: &mut Connection,
    event: Event,
    broadcast_tx: &broadcast::Sender<SequencedEvent>,
) -> Result<Published, BusError> {
    let tx = conn.transaction()?;
    let prev_max_seq: i64 =
        tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
    let (published, to_broadcast) = insert_event_in_tx(&tx, &event)?;
    if to_broadcast.is_some() {
        let _ = apply_session_event_in_tx(&tx, &event)?;
        advance_projection_cursor_if_synced(&tx, "sessions", "agents.%", prev_max_seq)?;
        advance_projection_cursor_if_synced(&tx, "task_state", "tasks.%", prev_max_seq)?;
    }
    tx.commit()?;

    if let Some(seq_ev) = to_broadcast {
        let _ = broadcast_tx.send(seq_ev);
    }

    Ok(published)
}

fn handle_transaction(
    conn: &mut Connection,
    state_updates: Vec<StateUpdate>,
    events: Vec<Event>,
    pending: std::collections::BTreeMap<String, Vec<u64>>,
    broadcast_tx: &broadcast::Sender<SequencedEvent>,
) -> Result<TransactionResult, BusError> {
    let tx = conn.transaction()?;
    let prev_max_seq: i64 =
        tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
    for (consumer, seqs) in pending {
        let current = handle_pending_inbox_events(&tx, &consumer)?;
        if !current.iter().map(|item| item.seq).eq(seqs.iter().copied()) {
            return Err(BusError::InvalidArgument(
                "pendências alteradas durante a retomada".into(),
            ));
        }
        for seq in seqs {
            crate::sqlite_consumers::dismiss_in_tx(&tx, &consumer, seq)?;
        }
    }
    let has_state_updates = !state_updates.is_empty();

    for upd in state_updates {
        let task_id_str = upd.task_id.as_str();
        let new_state_json = serde_json::to_string(&upd.new_state)?;
        let new_rev = i64::try_from(upd.new_state.revision).map_err(|_| {
            BusError::InvalidArgument(format!(
                "revisão fora do limite: {}",
                upd.new_state.revision
            ))
        })?;

        if upd.expected_revision == 0 {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT revision FROM task_state WHERE task_id = ?1",
                    params![task_id_str],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(actual_i64) = existing {
                return Err(BusError::CasConflict {
                    task_id: upd.task_id,
                    expected: 0,
                    actual: u64::try_from(actual_i64).ok(),
                });
            }

            tx.execute(
                "INSERT INTO task_state (task_id, revision, state) VALUES (?1, ?2, ?3)",
                params![task_id_str, new_rev, new_state_json],
            )?;
        } else {
            let expected_i64 = i64::try_from(upd.expected_revision).map_err(|_| {
                BusError::InvalidArgument(format!(
                    "expected_revision fora do limite: {}",
                    upd.expected_revision
                ))
            })?;
            let changed = tx.execute(
                "UPDATE task_state SET revision = ?1, state = ?2 WHERE task_id = ?3 AND revision = ?4",
                params![new_rev, new_state_json, task_id_str, expected_i64],
            )?;
            if changed == 0 {
                let actual: Option<i64> = tx
                    .query_row(
                        "SELECT revision FROM task_state WHERE task_id = ?1",
                        params![task_id_str],
                        |row| row.get(0),
                    )
                    .optional()?;
                return Err(BusError::CasConflict {
                    task_id: upd.task_id,
                    expected: upd.expected_revision,
                    actual: actual.and_then(|v| u64::try_from(v).ok()),
                });
            }
        }
    }

    let mut published = Vec::with_capacity(events.len());
    let mut to_broadcast = Vec::new();
    for ev in &events {
        let (pub_res, seq_ev) = insert_event_in_tx(&tx, ev)?;
        published.push(pub_res);
        if let Some(sev) = seq_ev {
            let _ = apply_session_event_in_tx(&tx, ev)?;
            to_broadcast.push(sev);
        }
    }
    if !to_broadcast.is_empty() {
        advance_projection_cursor_if_synced(&tx, "sessions", "agents.%", prev_max_seq)?;
    }
    if has_state_updates || !to_broadcast.is_empty() {
        advance_projection_cursor_if_synced(&tx, "task_state", "tasks.%", prev_max_seq)?;
    }

    tx.commit()?;

    for seq_ev in to_broadcast {
        let _ = broadcast_tx.send(seq_ev);
    }

    Ok(TransactionResult { published })
}

fn handle_list(
    conn: &Connection,
    filter: &SubjectFilter,
    from_seq: Option<u64>,
    limit: usize,
) -> Result<Vec<SequencedEvent>, BusError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let min_seq = i64::try_from(from_seq.unwrap_or(1)).unwrap_or(i64::MAX);
    let mut stmt =
        conn.prepare("SELECT seq, envelope FROM events WHERE seq >= ?1 ORDER BY seq ASC")?;
    let mut rows = stmt.query(params![min_seq])?;

    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let seq_i64: i64 = row.get(0)?;
        let envelope_json: String = row.get(1)?;
        let event: Event = serde_json::from_str(&envelope_json)?;
        if filter.matches(&event.subject) {
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            out.push(SequencedEvent { seq, event });
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

fn handle_fetch_batch_after(
    conn: &Connection,
    after_seq: u64,
    limit: usize,
) -> Result<BatchResult, BusError> {
    let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt =
        conn.prepare("SELECT seq, envelope FROM events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2")?;
    let mut rows = stmt.query(params![after_i64, limit_i64])?;

    let mut out = Vec::new();
    let mut max_seen = None;
    while let Some(row) = rows.next()? {
        let seq_i64: i64 = row.get(0)?;
        let seq = u64::try_from(seq_i64)
            .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
        let envelope_json: String = row.get(1)?;
        let event: Event = serde_json::from_str(&envelope_json)?;
        max_seen = Some(seq);
        out.push(SequencedEvent { seq, event });
    }
    Ok(BatchResult {
        events: out,
        max_seq: max_seen,
    })
}

fn handle_max_seq(conn: &Connection) -> Result<u64, BusError> {
    let max_i64: i64 = conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |row| {
        row.get(0)
    })?;
    u64::try_from(max_i64)
        .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {max_i64}")))
}

fn handle_get_event_by_id(
    conn: &Connection,
    id: &EventId,
) -> Result<Option<SequencedEvent>, BusError> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT seq, envelope FROM events WHERE id = ?1",
            params![id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((seq_i64, envelope)) => {
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let event: Event = serde_json::from_str(&envelope)?;
            Ok(Some(SequencedEvent { seq, event }))
        }
        None => Ok(None),
    }
}

fn handle_get_task_state(
    conn: &Connection,
    task_id: &TaskId,
) -> Result<Option<TaskState>, BusError> {
    let json_str: Option<String> = conn
        .query_row(
            "SELECT state FROM task_state WHERE task_id = ?1",
            params![task_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;

    match json_str {
        Some(s) => Ok(Some(serde_json::from_str(&s)?)),
        None => Ok(None),
    }
}

pub(crate) fn format_utc(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub(crate) fn parse_utc(raw: &str) -> Result<DateTime<Utc>, BusError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|err| BusError::InvalidEvent(format!("timestamp inválido '{raw}': {err}")))
}

struct SubStreamState {
    bus: SqliteBus,
    rx: broadcast::Receiver<SequencedEvent>,
    filter: SubjectFilter,
    last_seq: u64,
    buffer: VecDeque<SequencedEvent>,
    catching_up: bool,
    closed: bool,
}

impl EventBus for SqliteBus {
    fn publish(&self, event: Event) -> BoxFuture<'_, Result<Published, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::Publish {
                event: Box::new(event),
                reply,
            })
            .await
        })
    }

    fn subscribe(
        &self,
        filter: SubjectFilter,
        from_seq: Option<u64>,
    ) -> BoxFuture<'_, Result<BoxStream<'static, Result<SequencedEvent, BusError>>, BusError>> {
        Box::pin(async move {
            // Assina o broadcast ANTES de consultar o banco para evitar lacunas na transição.
            let rx = self.inner.broadcast_tx.subscribe();
            let (last_seq, catching_up) = match from_seq {
                Some(seq) => (seq.saturating_sub(1), true),
                None => {
                    let tip = self.send_cmd(|reply| DbCommand::MaxSeq { reply }).await?;
                    (tip, false)
                }
            };

            let state = SubStreamState {
                bus: self.clone(),
                rx,
                filter,
                last_seq,
                buffer: VecDeque::new(),
                catching_up,
                closed: false,
            };

            let stream = stream::unfold(state, |mut st| async move {
                loop {
                    if let Some(ev) = st.buffer.pop_front() {
                        return Some((Ok(ev), st));
                    }

                    if st.catching_up {
                        let after = st.last_seq;
                        match st
                            .bus
                            .send_cmd(|reply| DbCommand::FetchBatchAfter {
                                after_seq: after,
                                limit: BACKFILL_BATCH_SIZE,
                                reply,
                            })
                            .await
                        {
                            Ok(BatchResult {
                                events: batch,
                                max_seq: Some(max_seq),
                            }) => {
                                st.last_seq = max_seq;
                                for item in batch {
                                    if st.filter.matches(&item.event.subject) {
                                        st.buffer.push_back(item);
                                    }
                                }
                                continue;
                            }
                            Ok(BatchResult { max_seq: None, .. }) => {
                                st.catching_up = false;
                                if st.closed {
                                    return None;
                                }
                            }
                            Err(err) => {
                                st.closed = true;
                                return Some((Err(err), st));
                            }
                        }
                    }

                    if st.closed {
                        return None;
                    }

                    match st.rx.recv().await {
                        Ok(ev) => {
                            if ev.seq <= st.last_seq {
                                continue;
                            }
                            if ev.seq > st.last_seq + 1 {
                                st.catching_up = true;
                                continue;
                            }
                            st.last_seq = ev.seq;
                            if st.filter.matches(&ev.event.subject) {
                                return Some((Ok(ev), st));
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            st.catching_up = true;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            st.closed = true;
                            st.catching_up = true;
                        }
                    }
                }
            });

            Ok(Box::pin(stream) as BoxStream<'static, Result<SequencedEvent, BusError>>)
        })
    }

    fn latest_sequence(&self) -> BoxFuture<'_, Result<u64, BusError>> {
        Box::pin(async move { self.send_cmd(|reply| DbCommand::MaxSeq { reply }).await })
    }

    fn list(
        &self,
        filter: &SubjectFilter,
        from_seq: Option<u64>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>> {
        let filter = filter.clone();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::List {
                filter,
                from_seq,
                limit,
                reply,
            })
            .await
        })
    }

    fn transaction(
        &self,
        state_updates: Vec<StateUpdate>,
        events: Vec<Event>,
    ) -> BoxFuture<'_, Result<TransactionResult, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::Transaction {
                pending: Default::default(),
                state_updates,
                events,
                reply,
            })
            .await
        })
    }

    fn commit_resume(
        &self,
        events: Vec<Event>,
        pending: std::collections::BTreeMap<String, Vec<u64>>,
    ) -> BoxFuture<'_, Result<TransactionResult, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::Transaction {
                pending,
                state_updates: vec![],
                events,
                reply,
            })
            .await
        })
    }

    fn get_task_state(&self, id: &TaskId) -> BoxFuture<'_, Result<Option<TaskState>, BusError>> {
        let task_id = id.clone();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::GetTaskState { task_id, reply })
                .await
        })
    }

    fn ensure_consumer(
        &self,
        name: &str,
        filter: SubjectFilter,
        ack_wait: Duration,
        max_deliver: u32,
    ) -> BoxFuture<'_, Result<(), BusError>> {
        let name = name.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::EnsureConsumer {
                name,
                filter,
                ack_wait,
                max_deliver,
                reply,
            })
            .await
        })
    }

    fn fetch(
        &self,
        consumer: &str,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        self.fetch_correlated(consumer, None, max, wait)
    }

    fn fetch_correlated(
        &self,
        consumer: &str,
        correlation_id: Option<EventId>,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            let mut watch_rx = self.inner.watch_tx.subscribe();
            let overall_deadline = tokio::time::Instant::now() + wait;

            loop {
                let seen_ver = *watch_rx.borrow_and_update();
                let outcome = self
                    .send_cmd(|reply| DbCommand::TryFetch {
                        consumer: consumer.clone(),
                        correlation_id,
                        max,
                        reply,
                    })
                    .await?;

                if !outcome.deliveries.is_empty() || wait.is_zero() {
                    return Ok(outcome.deliveries);
                }

                let now_inst = tokio::time::Instant::now();
                if now_inst >= overall_deadline {
                    return Ok(Vec::new());
                }
                let remaining = overall_deadline - now_inst;

                // Se outra atualização ocorreu enquanto consultávamos o banco, tenta de novo sem dormir.
                if *watch_rx.borrow() != seen_ver {
                    continue;
                }

                let sleep_for = match outcome.next_deadline {
                    Some(dl) => {
                        let clock_now = self.inner.clock.now();
                        if dl <= clock_now {
                            continue;
                        }
                        let until_dl = (dl - clock_now).to_std().unwrap_or(Duration::ZERO);
                        remaining.min(until_dl)
                    }
                    None => remaining,
                };

                tokio::select! {
                    changed = watch_rx.changed() => {
                        if changed.is_err() {
                            return Err(BusError::BusClosed);
                        }
                    }
                    () = tokio::time::sleep(sleep_for) => {
                        if tokio::time::Instant::now() >= overall_deadline {
                            let final_try = self
                                .send_cmd(|reply| DbCommand::TryFetch {
                                    consumer: consumer.clone(),
                                    correlation_id,
                                    max,
                                    reply,
                                })
                                .await?;
                            return Ok(final_try.deliveries);
                        }
                    }
                }
            }
        })
    }

    fn count_unread(&self, consumer: &str) -> BoxFuture<'_, Result<u32, BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::CountUnread { consumer, reply })
                .await
        })
    }

    fn unread_event_ids(&self, consumer: &str) -> BoxFuture<'_, Result<Vec<EventId>, BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::UnreadEventIds { consumer, reply })
                .await
        })
    }

    fn pending_inbox_events(
        &self,
        consumer: &str,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::PendingInboxEvents { consumer, reply })
                .await
        })
    }

    fn dismiss_inbox_event(&self, consumer: &str, seq: u64) -> BoxFuture<'_, Result<(), BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::DismissInboxEvent {
                consumer,
                seq,
                reply,
            })
            .await
        })
    }

    fn remove_consumers(&self, names: &[String]) -> BoxFuture<'_, Result<usize, BusError>> {
        let names = names.to_vec();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::RemoveConsumers { names, reply })
                .await
        })
    }

    fn get_event_by_id(
        &self,
        id: &EventId,
    ) -> BoxFuture<'_, Result<Option<SequencedEvent>, BusError>> {
        let id = *id;
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::GetEventById { id, reply })
                .await
        })
    }

    fn ack(&self, consumer: &str, seq: u64) -> BoxFuture<'_, Result<(), BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::Ack {
                consumer,
                seq,
                reply,
            })
            .await
        })
    }

    fn nak(
        &self,
        consumer: &str,
        seq: u64,
        delay: Duration,
    ) -> BoxFuture<'_, Result<(), BusError>> {
        let consumer = consumer.to_string();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::Nak {
                consumer,
                seq,
                delay,
                reply,
            })
            .await
        })
    }

    fn next_pending_deadline(&self) -> BoxFuture<'_, Result<Option<DateTime<Utc>>, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::NextPendingDeadline { reply })
                .await
        })
    }

    fn process_expired(&self) -> BoxFuture<'_, Result<ExpiredReport, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::ProcessExpired { reply })
                .await
        })
    }

    fn recover_task_projections(&self, rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::RecoverTaskProjections { rebuild, reply })
                .await
        })
    }

    fn recover_session_projections(&self, rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::RecoverSessionProjections { rebuild, reply })
                .await
        })
    }

    fn get_session(&self, id: &SessionId) -> BoxFuture<'_, Result<Option<SessionInfo>, BusError>> {
        let session_id = id.clone();
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::GetSession { session_id, reply })
                .await
        })
    }

    fn list_sessions(
        &self,
        include_exited: bool,
    ) -> BoxFuture<'_, Result<Vec<SessionInfo>, BusError>> {
        Box::pin(async move {
            self.send_cmd(|reply| DbCommand::ListSessions {
                include_exited,
                reply,
            })
            .await
        })
    }

    fn subscribe_pending_changes(&self) -> watch::Receiver<u64> {
        self.inner.pending_watch_tx.subscribe()
    }
}

fn handle_recover_task_projections(
    conn: &mut Connection,
    rebuild: bool,
) -> Result<usize, BusError> {
    let tx = conn.transaction()?;
    let max_seq: i64 =
        tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;

    let start_seq = if rebuild {
        tx.execute("DELETE FROM task_state", [])?;
        tx.execute("DELETE FROM projections_meta WHERE name = 'task_state'", [])?;
        0
    } else {
        let cursor: i64 = tx
            .query_row(
                "SELECT cursor FROM projections_meta WHERE name = 'task_state'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let task_count: i64 = tx.query_row("SELECT COUNT(*) FROM task_state", [], |r| r.get(0))?;
        if task_count == 0 && max_seq > 0 {
            0
        } else {
            cursor
        }
    };

    if start_seq >= max_seq {
        tx.execute(
            "INSERT INTO projections_meta (name, cursor) VALUES ('task_state', ?1)
             ON CONFLICT(name) DO UPDATE SET cursor = excluded.cursor",
            params![max_seq],
        )?;
        tx.commit()?;
        return Ok(0);
    }

    let mut cache: HashMap<TaskId, TaskState> = HashMap::new();
    let mut applied = 0usize;

    {
        let mut stmt = tx.prepare("SELECT envelope FROM events WHERE seq > ?1 ORDER BY seq ASC")?;
        let mut rows = stmt.query(params![start_seq])?;
        while let Some(row) = rows.next()? {
            let envelope: String = row.get(0)?;
            let event: Event = serde_json::from_str(&envelope)?;
            if event.subject.as_str().starts_with("tasks.")
                && let Some(ref task_id) = event.task_id
            {
                if !rebuild && !cache.contains_key(task_id) {
                    let existing: Option<String> = tx
                        .query_row(
                            "SELECT state FROM task_state WHERE task_id = ?1",
                            params![task_id.as_str()],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if let Some(json_str) = existing {
                        let st: TaskState = serde_json::from_str(&json_str)?;
                        cache.insert(task_id.clone(), st);
                    }
                }
                let next = TaskState::apply(cache.get(task_id), &event)
                    .map_err(|err| BusError::InvalidEvent(err.to_string()))?;
                cache.insert(task_id.clone(), next);
                applied += 1;
            }
        }
    }

    for (task_id, state) in &cache {
        let rev = i64::try_from(state.revision).map_err(|_| {
            BusError::InvalidArgument(format!("revisão fora do limite: {}", state.revision))
        })?;
        let state_json = serde_json::to_string(state)?;
        tx.execute(
            "INSERT INTO task_state (task_id, revision, state) VALUES (?1, ?2, ?3)
             ON CONFLICT(task_id) DO UPDATE SET revision = excluded.revision, state = excluded.state",
            params![task_id.as_str(), rev, state_json],
        )?;
    }

    tx.execute(
        "INSERT INTO projections_meta (name, cursor) VALUES ('task_state', ?1)
         ON CONFLICT(name) DO UPDATE SET cursor = excluded.cursor",
        params![max_seq],
    )?;

    tx.commit()?;
    Ok(applied)
}

fn parse_agent_subject(subject: &Subject) -> Option<(&str, &str)> {
    let mut tokens = subject.tokens();
    let prefix = tokens.next()?;
    let session_id = tokens.next()?;
    let event_name = tokens.next()?;
    if prefix == "agents" && tokens.next().is_none() {
        Some((session_id, event_name))
    } else {
        None
    }
}

fn advance_projection_cursor_if_synced(
    tx: &Transaction<'_>,
    projection_name: &str,
    subject_like: &str,
    prev_max_seq: i64,
) -> Result<(), BusError> {
    let new_max_seq: i64 =
        tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;
    let cur_proj_cursor: Option<i64> = tx
        .query_row(
            "SELECT cursor FROM projections_meta WHERE name = ?1",
            params![projection_name],
            |r| r.get(0),
        )
        .optional()?;
    let synced = match cur_proj_cursor {
        Some(c) => c >= prev_max_seq,
        None => {
            let prior_events: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE seq <= ?1 AND subject LIKE ?2)",
                params![prev_max_seq, subject_like],
                |r| r.get(0),
            )?;
            !prior_events
        }
    };
    if synced {
        tx.execute(
            "INSERT INTO projections_meta (name, cursor) VALUES (?1, ?2)
             ON CONFLICT(name) DO UPDATE SET cursor = excluded.cursor",
            params![projection_name, new_max_seq],
        )?;
    }
    Ok(())
}

fn apply_session_event_in_tx(tx: &Transaction<'_>, event: &Event) -> Result<bool, BusError> {
    let Some((session_id, event_name)) = parse_agent_subject(&event.subject) else {
        return Ok(false);
    };
    match event_name {
        "spawned" => {
            let payload: AgentSpawnedPayload = serde_json::from_value(event.payload.clone())
                .map_err(|err| {
                    BusError::InvalidEvent(format!(
                        "payload inválido em agents.{session_id}.spawned: {err}"
                    ))
                })?;
            let info = payload.session;
            let started_at = format_utc(info.started_at);
            let ended_at = info.ended_at.map(format_utc);
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "INSERT INTO sessions (session_id, started_at, ended_at, info)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(session_id) DO UPDATE SET
                   started_at = excluded.started_at,
                   ended_at = excluded.ended_at,
                   info = excluded.info",
                params![session_id, started_at, ended_at, info_json],
            )?;
            Ok(true)
        }
        "state_changed" => {
            let payload: AgentStateChangedPayload = serde_json::from_value(event.payload.clone())
                .map_err(|err| {
                BusError::InvalidEvent(format!(
                    "payload inválido em agents.{session_id}.state_changed: {err}"
                ))
            })?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT info FROM sessions WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(json_str) = existing else {
                return Err(BusError::InvalidEvent(format!(
                    "agents.{session_id}.state_changed sem evento spawned prévio"
                )));
            };
            let mut info: SessionInfo = serde_json::from_str(&json_str)?;
            info.state = payload.change.state;
            if payload.change.state.is_exited() {
                if info.ended_at.is_none() {
                    info.ended_at = Some(event.ts);
                }
                info.pid = None;
                info.attached_clients = 0;
            }
            let ended_at = info.ended_at.map(format_utc);
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "UPDATE sessions SET ended_at = ?1, info = ?2 WHERE session_id = ?3",
                params![ended_at, info_json, session_id],
            )?;
            Ok(true)
        }
        "exited" => {
            let payload: AgentExitedPayload = serde_json::from_value(event.payload.clone())
                .map_err(|err| {
                    BusError::InvalidEvent(format!(
                        "payload inválido em agents.{session_id}.exited: {err}"
                    ))
                })?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT info FROM sessions WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(json_str) = existing else {
                return Err(BusError::InvalidEvent(format!(
                    "agents.{session_id}.exited sem evento spawned prévio"
                )));
            };
            let mut info: SessionInfo = serde_json::from_str(&json_str)?;
            info.state = SessionState::Exited {
                code: payload.exit_code,
            };
            info.ended_at = Some(event.ts);
            info.end_reason = Some(payload.reason);
            info.pid = None;
            info.attached_clients = 0;
            let ended_at = format_utc(event.ts);
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "UPDATE sessions SET ended_at = ?1, info = ?2 WHERE session_id = ?3",
                params![ended_at, info_json, session_id],
            )?;
            Ok(true)
        }
        "native_session" => {
            let Some(native_id) = event
                .payload
                .get("native_session_id")
                .and_then(serde_json::Value::as_str)
            else {
                return Ok(false);
            };
            let existing: Option<String> = tx
                .query_row(
                    "SELECT info FROM sessions WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(json_str) = existing else {
                return Ok(false);
            };
            let mut info: SessionInfo = serde_json::from_str(&json_str)?;
            info.native_session_id = Some(native_id.to_string());
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "UPDATE sessions SET info = ?1 WHERE session_id = ?2",
                params![info_json, session_id],
            )?;
            Ok(true)
        }
        "hook_failure" => {
            let payload: AgentHookFailurePayload = serde_json::from_value(event.payload.clone())
                .map_err(|err| {
                    BusError::InvalidEvent(format!(
                        "payload inválido em agents.{session_id}.hook_failure: {err}"
                    ))
                })?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT info FROM sessions WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(json_str) = existing else {
                return Ok(false);
            };
            let mut info: SessionInfo = serde_json::from_str(&json_str)?;
            info.warning = Some(payload.detail);
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "UPDATE sessions SET info = ?1 WHERE session_id = ?2",
                params![info_json, session_id],
            )?;
            Ok(true)
        }
        "turn_failed" => {
            let payload: AgentTurnFailedPayload = serde_json::from_value(event.payload.clone())
                .map_err(|err| {
                    BusError::InvalidEvent(format!(
                        "payload inválido em agents.{session_id}.turn_failed: {err}"
                    ))
                })?;
            let existing: Option<String> = tx
                .query_row(
                    "SELECT info FROM sessions WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(json_str) = existing else {
                return Ok(false);
            };
            let mut info: SessionInfo = serde_json::from_str(&json_str)?;
            info.warning = Some(payload.warning_text());
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "UPDATE sessions SET info = ?1 WHERE session_id = ?2",
                params![info_json, session_id],
            )?;
            Ok(true)
        }
        "warning_cleared" => {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT info FROM sessions WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(json_str) = existing else {
                return Ok(false);
            };
            let mut info: SessionInfo = serde_json::from_str(&json_str)?;
            info.warning = None;
            let info_json = serde_json::to_string(&info)?;
            tx.execute(
                "UPDATE sessions SET info = ?1 WHERE session_id = ?2",
                params![info_json, session_id],
            )?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn handle_get_session(
    conn: &Connection,
    session_id: &SessionId,
) -> Result<Option<SessionInfo>, BusError> {
    let json_str: Option<String> = conn
        .query_row(
            "SELECT info FROM sessions WHERE session_id = ?1",
            params![session_id.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    match json_str {
        Some(s) => Ok(Some(serde_json::from_str(&s)?)),
        None => Ok(None),
    }
}

fn handle_list_sessions(
    conn: &Connection,
    include_exited: bool,
) -> Result<Vec<SessionInfo>, BusError> {
    let sql = if include_exited {
        "SELECT info FROM sessions ORDER BY started_at ASC"
    } else {
        "SELECT info FROM sessions WHERE ended_at IS NULL ORDER BY started_at ASC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let json_str: String = row.get(0)?;
        out.push(serde_json::from_str(&json_str)?);
    }
    Ok(out)
}

fn handle_recover_session_projections(
    conn: &mut Connection,
    rebuild: bool,
) -> Result<usize, BusError> {
    let tx = conn.transaction()?;
    let max_seq: i64 =
        tx.query_row("SELECT COALESCE(MAX(seq), 0) FROM events", [], |r| r.get(0))?;

    let start_seq = if rebuild {
        tx.execute("DELETE FROM sessions", [])?;
        tx.execute("DELETE FROM projections_meta WHERE name = 'sessions'", [])?;
        0
    } else {
        let cursor: i64 = tx
            .query_row(
                "SELECT cursor FROM projections_meta WHERE name = 'sessions'",
                [],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let session_count: i64 = tx.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
        if session_count == 0 && max_seq > 0 {
            0
        } else {
            cursor
        }
    };

    if start_seq >= max_seq {
        tx.execute(
            "INSERT INTO projections_meta (name, cursor) VALUES ('sessions', ?1)
             ON CONFLICT(name) DO UPDATE SET cursor = excluded.cursor",
            params![max_seq],
        )?;
        tx.commit()?;
        return Ok(0);
    }

    let mut applied = 0usize;
    {
        let mut stmt = tx.prepare("SELECT envelope FROM events WHERE seq > ?1 ORDER BY seq ASC")?;
        let mut rows = stmt.query(params![start_seq])?;
        while let Some(row) = rows.next()? {
            let envelope: String = row.get(0)?;
            let event: Event = serde_json::from_str(&envelope)?;
            if apply_session_event_in_tx(&tx, &event)? {
                applied += 1;
            }
        }
    }

    tx.execute(
        "INSERT INTO projections_meta (name, cursor) VALUES ('sessions', ?1)
         ON CONFLICT(name) DO UPDATE SET cursor = excluded.cursor",
        params![max_seq],
    )?;

    tx.commit()?;
    Ok(applied)
}

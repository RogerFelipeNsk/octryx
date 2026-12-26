//! Lógica SQLite para consumers duráveis, ack, nak, reentrega e advisories (TASK-005).

use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use octryx_core::{Event, EventBuilder, EventId, Participant, Subject, SubjectFilter};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::broadcast;

use crate::bus::{Delivery, ExpiredReport, SequencedEvent};
use crate::error::BusError;
use crate::sqlite::{format_utc, insert_event_in_tx, parse_utc};

pub(crate) struct FetchOutcome {
    pub(crate) deliveries: Vec<Delivery>,
    pub(crate) next_deadline: Option<DateTime<Utc>>,
}

struct ConsumerConfig {
    filter: SubjectFilter,
    ack_wait_ms: i64,
    max_deliver: u32,
    cursor: u64,
}

fn load_consumer(tx: &Transaction<'_>, name: &str) -> Result<ConsumerConfig, BusError> {
    let row: Option<(String, i64, i64, i64)> = tx
        .query_row(
            "SELECT filter, ack_wait_ms, max_deliver, cursor FROM consumers WHERE name = ?1",
            params![name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let Some((filter_str, ack_wait_ms, max_deliver_i64, cursor_i64)) = row else {
        return Err(BusError::ConsumerNotFound(name.to_string()));
    };

    let filter = SubjectFilter::parse(&filter_str)
        .map_err(|err| BusError::InvalidEvent(format!("filtro inválido no banco: {err}")))?;
    let max_deliver = u32::try_from(max_deliver_i64).map_err(|_| {
        BusError::InvalidEvent(format!("max_deliver inválido no banco: {max_deliver_i64}"))
    })?;
    let cursor = u64::try_from(cursor_i64)
        .map_err(|_| BusError::InvalidEvent(format!("cursor inválido no banco: {cursor_i64}")))?;

    Ok(ConsumerConfig {
        filter,
        ack_wait_ms,
        max_deliver,
        cursor,
    })
}

fn duration_to_chrono(dur: Duration) -> Result<ChronoDuration, BusError> {
    ChronoDuration::from_std(dur)
        .map_err(|err| BusError::InvalidArgument(format!("duração fora do limite: {err}")))
}

fn build_max_deliveries_advisory(
    consumer: &str,
    seq: u64,
    attempts: u32,
    now: DateTime<Utc>,
) -> Result<Event, BusError> {
    let subject = Subject::advisory("consumer.max_deliveries")
        .map_err(|err| BusError::InvalidEvent(err.to_string()))?;
    Ok(EventBuilder::new(subject, "consumer.max_deliveries")
        .payload(serde_json::json!({
            "consumer": consumer,
            "seq": seq,
            "attempts": attempts,
        }))
        .build_with_source(Participant::Core, EventId::new(), now))
}

pub(crate) fn handle_ensure_consumer(
    conn: &mut Connection,
    name: &str,
    filter: &SubjectFilter,
    ack_wait: Duration,
    max_deliver: u32,
) -> Result<(), BusError> {
    if name.trim().is_empty() {
        return Err(BusError::InvalidArgument(
            "nome do consumer não pode ser vazio".to_string(),
        ));
    }
    if ack_wait.is_zero() {
        return Err(BusError::InvalidArgument(
            "ack_wait deve ser maior que zero".to_string(),
        ));
    }
    if max_deliver == 0 {
        return Err(BusError::InvalidArgument(
            "max_deliver deve ser maior ou igual a 1".to_string(),
        ));
    }
    let ack_wait_ms = i64::try_from(ack_wait.as_millis())
        .map_err(|_| BusError::InvalidArgument("ack_wait excede o limite suportado".to_string()))?;
    let max_deliver_i64 = i64::from(max_deliver);

    let tx = conn.transaction()?;
    let existing: Option<(String, i64, i64)> = tx
        .query_row(
            "SELECT filter, ack_wait_ms, max_deliver FROM consumers WHERE name = ?1",
            params![name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    if let Some((cur_filter, cur_ack_wait_ms, cur_max_deliver)) = existing {
        if cur_filter != filter.as_str() {
            return Err(BusError::ConsumerConfigMismatch {
                name: name.to_string(),
                reason: format!("filter esperado '{cur_filter}', recebido '{filter}'"),
            });
        }
        if cur_ack_wait_ms != ack_wait_ms {
            return Err(BusError::ConsumerConfigMismatch {
                name: name.to_string(),
                reason: format!("ack_wait_ms esperado {cur_ack_wait_ms}, recebido {ack_wait_ms}"),
            });
        }
        if cur_max_deliver != max_deliver_i64 {
            return Err(BusError::ConsumerConfigMismatch {
                name: name.to_string(),
                reason: format!(
                    "max_deliver esperado {cur_max_deliver}, recebido {max_deliver_i64}"
                ),
            });
        }
        return Ok(());
    }

    tx.execute(
        "INSERT INTO consumers (name, filter, ack_wait_ms, max_deliver, cursor)
         VALUES (?1, ?2, ?3, ?4, 0)",
        params![name, filter.as_str(), ack_wait_ms, max_deliver_i64],
    )?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn handle_try_fetch_correlated(
    conn: &mut Connection,
    consumer: &str,
    correlation_id: Option<EventId>,
    max: usize,
    now: DateTime<Utc>,
    broadcast_tx: &broadcast::Sender<SequencedEvent>,
) -> Result<(FetchOutcome, bool, Option<DateTime<Utc>>), BusError> {
    let tx = conn.transaction()?;
    let cfg = load_consumer(&tx, consumer)?;

    if max == 0 {
        return Ok((
            FetchOutcome {
                deliveries: Vec::new(),
                next_deadline: None,
            },
            false,
            None,
        ));
    }

    let now_str = format_utc(now);
    let ack_delta = ChronoDuration::milliseconds(cfg.ack_wait_ms);
    let next_deadline_dt = now + ack_delta;
    let next_deadline_str = format_utc(next_deadline_dt);

    let mut advisories = Vec::new();
    let mut deliveries = Vec::with_capacity(max);

    // 1. Varrer pendências vencidas em ordem de seq:
    //    - Se deliveries >= max_deliver: remove de pending e gera advisory.
    //    - Caso contrário, se ainda há vaga no lote e casa com `correlation_id`, reentrega incrementando deliveries.
    let expired_rows: Vec<(i64, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT seq, deliveries FROM pending
             WHERE consumer = ?1 AND deadline <= ?2
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![consumer, now_str], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    for (seq_i64, deliveries_i64) in expired_rows {
        let seq = u64::try_from(seq_i64)
            .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
        let attempt = u32::try_from(deliveries_i64).map_err(|_| {
            BusError::InvalidEvent(format!("deliveries negativo no banco: {deliveries_i64}"))
        })?;

        if attempt >= cfg.max_deliver {
            tx.execute(
                "DELETE FROM pending WHERE consumer = ?1 AND seq = ?2",
                params![consumer, seq_i64],
            )?;
            let advisory = build_max_deliveries_advisory(consumer, seq, attempt, now)?;
            let (_, seq_ev) = insert_event_in_tx(&tx, &advisory)?;
            if let Some(sev) = seq_ev {
                advisories.push(sev);
            }
            continue;
        }

        if deliveries.len() >= max {
            continue;
        }

        let envelope: String = tx.query_row(
            "SELECT envelope FROM events WHERE seq = ?1",
            params![seq_i64],
            |r| r.get(0),
        )?;
        let event: Event = serde_json::from_str(&envelope)?;
        if let Some(cid) = correlation_id
            && event.correlation_id != Some(cid)
        {
            continue;
        }
        let new_attempt = attempt + 1;

        tx.execute(
            "UPDATE pending SET deliveries = ?1, deadline = ?2
             WHERE consumer = ?3 AND seq = ?4",
            params![i64::from(new_attempt), next_deadline_str, consumer, seq_i64],
        )?;

        deliveries.push(Delivery {
            seq,
            event,
            attempt: new_attempt,
        });
    }

    // 2. Mensagens adiadas anteriormente por filtro de correlação, em ordem de seq.
    if deliveries.len() < max {
        let deferred_rows: Vec<i64> = {
            let mut stmt = tx.prepare(
                "SELECT seq FROM inbox_deferred
                 WHERE consumer = ?1
                 ORDER BY seq ASC",
            )?;
            let rows = stmt.query_map(params![consumer], |r| r.get(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };

        for seq_i64 in deferred_rows {
            if deliveries.len() >= max {
                break;
            }
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let envelope: String = tx.query_row(
                "SELECT envelope FROM events WHERE seq = ?1",
                params![seq_i64],
                |r| r.get(0),
            )?;
            let event: Event = serde_json::from_str(&envelope)?;
            if let Some(cid) = correlation_id
                && event.correlation_id != Some(cid)
            {
                continue;
            }
            tx.execute(
                "DELETE FROM inbox_deferred WHERE consumer = ?1 AND seq = ?2",
                params![consumer, seq_i64],
            )?;
            tx.execute(
                "INSERT INTO pending (consumer, seq, deliveries, deadline)
                 VALUES (?1, ?2, 1, ?3)",
                params![consumer, seq_i64, next_deadline_str],
            )?;
            deliveries.push(Delivery {
                seq,
                event,
                attempt: 1,
            });
        }
    }

    // 3. Se ainda cabe no lote, buscar eventos novos após o cursor.
    let mut new_cursor = cfg.cursor;
    if deliveries.len() < max {
        let cursor_i64 = i64::try_from(cfg.cursor).unwrap_or(i64::MAX);
        let mut stmt =
            tx.prepare("SELECT seq, envelope FROM events WHERE seq > ?1 ORDER BY seq ASC")?;
        let mut rows = stmt.query(params![cursor_i64])?;
        while let Some(row) = rows.next()? {
            let seq_i64: i64 = row.get(0)?;
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let envelope: String = row.get(1)?;
            let event: Event = serde_json::from_str(&envelope)?;
            new_cursor = seq;

            if cfg.filter.matches(&event.subject) {
                if let Some(cid) = correlation_id
                    && event.correlation_id != Some(cid)
                {
                    tx.execute(
                        "INSERT OR IGNORE INTO inbox_deferred (consumer, seq) VALUES (?1, ?2)",
                        params![consumer, seq_i64],
                    )?;
                    continue;
                }
                tx.execute(
                    "INSERT INTO pending (consumer, seq, deliveries, deadline)
                     VALUES (?1, ?2, 1, ?3)",
                    params![consumer, seq_i64, next_deadline_str],
                )?;
                deliveries.push(Delivery {
                    seq,
                    event,
                    attempt: 1,
                });
                if deliveries.len() >= max {
                    break;
                }
            }
        }
    }

    if new_cursor != cfg.cursor {
        let new_cursor_i64 = i64::try_from(new_cursor).unwrap_or(i64::MAX);
        tx.execute(
            "UPDATE consumers SET cursor = ?1 WHERE name = ?2",
            params![new_cursor_i64, consumer],
        )?;
    }

    // Se nada foi entregue agora, informa o próximo deadline relevante para dormir até ele.
    let next_deadline = if deliveries.is_empty() {
        match correlation_id {
            None => {
                let dl_str: Option<String> = tx
                    .query_row(
                        "SELECT MIN(deadline) FROM pending WHERE consumer = ?1",
                        params![consumer],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                match dl_str {
                    Some(s) => Some(parse_utc(&s)?),
                    None => None,
                }
            }
            Some(cid) => {
                let mut stmt = tx.prepare(
                    "SELECT p.deadline, e.envelope
                     FROM pending p
                     JOIN events e ON e.seq = p.seq
                     WHERE p.consumer = ?1
                     ORDER BY p.deadline ASC",
                )?;
                let mut rows = stmt.query(params![consumer])?;
                let mut matched_dl: Option<DateTime<Utc>> = None;
                while let Some(row) = rows.next()? {
                    let dl_str: String = row.get(0)?;
                    let envelope: String = row.get(1)?;
                    let event: Event = serde_json::from_str(&envelope)?;
                    if event.correlation_id == Some(cid) {
                        matched_dl = Some(parse_utc(&dl_str)?);
                        break;
                    }
                }
                matched_dl
            }
        }
    } else {
        None
    };

    tx.commit()?;

    let emitted_advisory = !advisories.is_empty();
    let written_deadline = if deliveries.is_empty() {
        None
    } else {
        Some(next_deadline_dt)
    };
    for sev in advisories {
        let _ = broadcast_tx.send(sev);
    }

    Ok((
        FetchOutcome {
            deliveries,
            next_deadline,
        },
        emitted_advisory,
        written_deadline,
    ))
}

pub(crate) fn handle_count_unread(
    conn: &Connection,
    consumer: &str,
    now: DateTime<Utc>,
) -> Result<u32, BusError> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT filter, cursor FROM consumers WHERE name = ?1",
            params![consumer],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((filter_str, cursor_i64)) = row else {
        return Err(BusError::ConsumerNotFound(consumer.to_string()));
    };
    let filter = SubjectFilter::parse(&filter_str)
        .map_err(|err| BusError::InvalidEvent(format!("filtro inválido no banco: {err}")))?;
    let now_str = format_utc(now);

    let expired_pending: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pending WHERE consumer = ?1 AND deadline <= ?2",
        params![consumer, now_str],
        |r| r.get(0),
    )?;
    let deferred: i64 = conn.query_row(
        "SELECT COUNT(*) FROM inbox_deferred WHERE consumer = ?1",
        params![consumer],
        |r| r.get(0),
    )?;

    let mut after_cursor: u64 = 0;
    let mut stmt = conn.prepare("SELECT subject FROM events WHERE seq > ?1 ORDER BY seq ASC")?;
    let mut rows = stmt.query(params![cursor_i64])?;
    while let Some(row) = rows.next()? {
        let subject_str: String = row.get(0)?;
        let subject = Subject::parse(&subject_str)
            .map_err(|err| BusError::InvalidEvent(format!("subject inválido no banco: {err}")))?;
        if filter.matches(&subject) {
            after_cursor = after_cursor.saturating_add(1);
        }
    }

    let total = u64::try_from(expired_pending.max(0))
        .unwrap_or(0)
        .saturating_add(u64::try_from(deferred.max(0)).unwrap_or(0))
        .saturating_add(after_cursor);
    Ok(u32::try_from(total).unwrap_or(u32::MAX))
}

pub(crate) fn handle_unread_event_ids(
    conn: &Connection,
    consumer: &str,
    now: DateTime<Utc>,
) -> Result<Vec<EventId>, BusError> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT filter, cursor FROM consumers WHERE name = ?1",
            params![consumer],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((filter_str, cursor_i64)) = row else {
        return Err(BusError::ConsumerNotFound(consumer.to_string()));
    };
    let filter = SubjectFilter::parse(&filter_str)
        .map_err(|err| BusError::InvalidEvent(format!("filtro inválido no banco: {err}")))?;
    let now_str = format_utc(now);

    let mut out: Vec<(i64, EventId)> = Vec::new();

    {
        let mut stmt = conn.prepare(
            "SELECT p.seq, e.id
             FROM pending p
             JOIN events e ON e.seq = p.seq
             WHERE p.consumer = ?1 AND p.deadline <= ?2
             ORDER BY p.seq ASC",
        )?;
        let mut rows = stmt.query(params![consumer, now_str])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let id_str: String = row.get(1)?;
            let id = EventId::parse(&id_str)
                .map_err(|err| BusError::InvalidEvent(format!("id inválido no banco: {err}")))?;
            out.push((seq, id));
        }
    }

    {
        let mut stmt = conn.prepare(
            "SELECT d.seq, e.id
             FROM inbox_deferred d
             JOIN events e ON e.seq = d.seq
             WHERE d.consumer = ?1
             ORDER BY d.seq ASC",
        )?;
        let mut rows = stmt.query(params![consumer])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let id_str: String = row.get(1)?;
            let id = EventId::parse(&id_str)
                .map_err(|err| BusError::InvalidEvent(format!("id inválido no banco: {err}")))?;
            out.push((seq, id));
        }
    }

    {
        let mut stmt =
            conn.prepare("SELECT seq, id, subject FROM events WHERE seq > ?1 ORDER BY seq ASC")?;
        let mut rows = stmt.query(params![cursor_i64])?;
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let id_str: String = row.get(1)?;
            let subject_str: String = row.get(2)?;
            let subject = Subject::parse(&subject_str).map_err(|err| {
                BusError::InvalidEvent(format!("subject inválido no banco: {err}"))
            })?;
            if filter.matches(&subject) {
                let id = EventId::parse(&id_str).map_err(|err| {
                    BusError::InvalidEvent(format!("id inválido no banco: {err}"))
                })?;
                out.push((seq, id));
            }
        }
    }

    out.sort_by_key(|(seq, _)| *seq);
    Ok(out.into_iter().map(|(_, id)| id).collect())
}

pub(crate) fn handle_pending_inbox_events(
    conn: &Connection,
    consumer: &str,
) -> Result<Vec<SequencedEvent>, BusError> {
    let row: Option<(String, i64)> = conn
        .query_row(
            "SELECT filter, cursor FROM consumers WHERE name = ?1",
            params![consumer],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((filter_str, cursor_i64)) = row else {
        return Ok(Vec::new());
    };
    let filter = SubjectFilter::parse(&filter_str)
        .map_err(|err| BusError::InvalidEvent(format!("filtro inválido no banco: {err}")))?;

    let mut by_seq = std::collections::BTreeMap::<u64, Event>::new();

    {
        let mut stmt = conn.prepare(
            "SELECT p.seq, e.envelope
             FROM pending p
             JOIN events e ON e.seq = p.seq
             WHERE p.consumer = ?1
             ORDER BY p.seq ASC",
        )?;
        let mut rows = stmt.query(params![consumer])?;
        while let Some(row) = rows.next()? {
            let seq_i64: i64 = row.get(0)?;
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let envelope: String = row.get(1)?;
            let event: Event = serde_json::from_str(&envelope)?;
            by_seq.insert(seq, event);
        }
    }

    {
        let mut stmt = conn.prepare(
            "SELECT d.seq, e.envelope
             FROM inbox_deferred d
             JOIN events e ON e.seq = d.seq
             WHERE d.consumer = ?1
             ORDER BY d.seq ASC",
        )?;
        let mut rows = stmt.query(params![consumer])?;
        while let Some(row) = rows.next()? {
            let seq_i64: i64 = row.get(0)?;
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let envelope: String = row.get(1)?;
            let event: Event = serde_json::from_str(&envelope)?;
            by_seq.insert(seq, event);
        }
    }

    {
        let mut stmt =
            conn.prepare("SELECT seq, envelope FROM events WHERE seq > ?1 ORDER BY seq ASC")?;
        let mut rows = stmt.query(params![cursor_i64])?;
        while let Some(row) = rows.next()? {
            let seq_i64: i64 = row.get(0)?;
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let envelope: String = row.get(1)?;
            let event: Event = serde_json::from_str(&envelope)?;
            if filter.matches(&event.subject) {
                by_seq.insert(seq, event);
            }
        }
    }

    Ok(by_seq
        .into_iter()
        .map(|(seq, event)| SequencedEvent { seq, event })
        .collect())
}

pub(crate) fn handle_dismiss_inbox_event(
    conn: &mut Connection,
    consumer: &str,
    seq: u64,
) -> Result<(), BusError> {
    let tx = conn.transaction()?;
    dismiss_in_tx(&tx, consumer, seq)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn dismiss_in_tx(
    tx: &rusqlite::Transaction<'_>,
    consumer: &str,
    seq: u64,
) -> Result<(), BusError> {
    let cfg = match load_consumer(tx, consumer) {
        Ok(cfg) => cfg,
        Err(BusError::ConsumerNotFound(_)) => return Ok(()),
        Err(err) => return Err(err),
    };
    let seq_i64 = i64::try_from(seq)
        .map_err(|_| BusError::InvalidArgument(format!("seq fora do limite: {seq}")))?;

    tx.execute(
        "DELETE FROM pending WHERE consumer = ?1 AND seq = ?2",
        params![consumer, seq_i64],
    )?;
    tx.execute(
        "DELETE FROM inbox_deferred WHERE consumer = ?1 AND seq = ?2",
        params![consumer, seq_i64],
    )?;

    if seq > cfg.cursor {
        let cursor_i64 = i64::try_from(cfg.cursor).unwrap_or(i64::MAX);
        let mut to_defer = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT seq, subject FROM events WHERE seq > ?1 AND seq < ?2 ORDER BY seq ASC",
            )?;
            let mut rows = stmt.query(params![cursor_i64, seq_i64])?;
            while let Some(row) = rows.next()? {
                let s_i64: i64 = row.get(0)?;
                let subj_str: String = row.get(1)?;
                let subj = Subject::parse(&subj_str).map_err(|err| {
                    BusError::InvalidEvent(format!("subject inválido no banco: {err}"))
                })?;
                if cfg.filter.matches(&subj) {
                    to_defer.push(s_i64);
                }
            }
        }
        for s_i64 in to_defer {
            tx.execute(
                "INSERT OR IGNORE INTO inbox_deferred (consumer, seq) VALUES (?1, ?2)",
                params![consumer, s_i64],
            )?;
        }
        tx.execute(
            "UPDATE consumers SET cursor = ?1 WHERE name = ?2",
            params![seq_i64, consumer],
        )?;
    }

    Ok(())
}

/// Remove os consumers informados e suas linhas em `pending` e `inbox_deferred` na mesma transação.
/// Retorna `(consumers_removidos, houve_mudanca_em_alguma_tabela)`.
pub(crate) fn handle_remove_consumers(
    conn: &mut Connection,
    names: &[String],
) -> Result<(usize, bool), BusError> {
    if names.is_empty() {
        return Ok((0, false));
    }
    let tx = conn.transaction()?;
    let mut removed_consumers = 0usize;
    let mut changed = false;
    for name in names {
        let pending = tx.execute("DELETE FROM pending WHERE consumer = ?1", params![name])?;
        let deferred = tx.execute(
            "DELETE FROM inbox_deferred WHERE consumer = ?1",
            params![name],
        )?;
        let consumers = tx.execute("DELETE FROM consumers WHERE name = ?1", params![name])?;
        removed_consumers += consumers;
        if pending > 0 || deferred > 0 || consumers > 0 {
            changed = true;
        }
    }
    tx.commit()?;
    Ok((removed_consumers, changed))
}

pub(crate) fn handle_ack(conn: &mut Connection, consumer: &str, seq: u64) -> Result<(), BusError> {
    let tx = conn.transaction()?;
    let _ = load_consumer(&tx, consumer)?;
    let seq_i64 = i64::try_from(seq)
        .map_err(|_| BusError::InvalidArgument(format!("seq fora do limite: {seq}")))?;
    let removed = tx.execute(
        "DELETE FROM pending WHERE consumer = ?1 AND seq = ?2",
        params![consumer, seq_i64],
    )?;
    if removed == 0 {
        return Err(BusError::PendingNotFound {
            consumer: consumer.to_string(),
            seq,
        });
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn handle_nak(
    conn: &mut Connection,
    consumer: &str,
    seq: u64,
    delay: Duration,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, BusError> {
    let tx = conn.transaction()?;
    let _ = load_consumer(&tx, consumer)?;
    let seq_i64 = i64::try_from(seq)
        .map_err(|_| BusError::InvalidArgument(format!("seq fora do limite: {seq}")))?;
    let delta = duration_to_chrono(delay)?;
    let new_deadline_dt = now + delta;
    let new_deadline = format_utc(new_deadline_dt);

    let updated = tx.execute(
        "UPDATE pending SET deadline = ?1 WHERE consumer = ?2 AND seq = ?3",
        params![new_deadline, consumer, seq_i64],
    )?;
    if updated == 0 {
        return Err(BusError::PendingNotFound {
            consumer: consumer.to_string(),
            seq,
        });
    }
    tx.commit()?;
    Ok(new_deadline_dt)
}

pub(crate) fn handle_next_pending_deadline(
    conn: &Connection,
    last_processed: Option<DateTime<Utc>>,
) -> Result<Option<DateTime<Utc>>, BusError> {
    let dl: Option<String> = match last_processed {
        Some(mark) => {
            let mark_str = format_utc(mark);
            conn.query_row(
                "SELECT MIN(deadline) FROM pending WHERE deadline > ?1",
                params![mark_str],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
        }
        None => conn
            .query_row("SELECT MIN(deadline) FROM pending", [], |r| r.get(0))
            .optional()?
            .flatten(),
    };
    match dl {
        Some(s) => Ok(Some(parse_utc(&s)?)),
        None => Ok(None),
    }
}

pub(crate) fn handle_process_expired(
    conn: &mut Connection,
    now: DateTime<Utc>,
    last_processed: Option<DateTime<Utc>>,
    broadcast_tx: &broadcast::Sender<SequencedEvent>,
) -> Result<(ExpiredReport, bool), BusError> {
    let tx = conn.transaction()?;
    let now_str = format_utc(now);
    let mark_str = last_processed.map(format_utc);

    let expired: Vec<(String, i64, i64, i64, String)> = {
        let mut stmt = tx.prepare(
            "SELECT p.consumer, p.seq, p.deliveries, c.max_deliver, p.deadline
             FROM pending p
             JOIN consumers c ON c.name = p.consumer
             WHERE p.deadline <= ?1
             ORDER BY p.seq ASC",
        )?;
        let rows = stmt.query_map(params![now_str], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        rows.collect::<Result<Vec<_>, _>>()?
    };

    let mut report = ExpiredReport::default();
    let mut advisories = Vec::new();
    let mut has_new_redeliverable = false;

    for (consumer_name, seq_i64, deliveries_i64, max_deliver_i64, deadline_str) in expired {
        if deliveries_i64 >= max_deliver_i64 {
            let seq = u64::try_from(seq_i64)
                .map_err(|_| BusError::InvalidEvent(format!("seq negativo no banco: {seq_i64}")))?;
            let attempts = u32::try_from(deliveries_i64).map_err(|_| {
                BusError::InvalidEvent(format!("deliveries negativo no banco: {deliveries_i64}"))
            })?;

            tx.execute(
                "DELETE FROM pending WHERE consumer = ?1 AND seq = ?2",
                params![consumer_name, seq_i64],
            )?;
            let advisory = build_max_deliveries_advisory(&consumer_name, seq, attempts, now)?;
            let (_, seq_ev) = insert_event_in_tx(&tx, &advisory)?;
            if let Some(sev) = seq_ev {
                advisories.push(sev);
            }
            report.max_deliver_exceeded += 1;
        } else {
            report.redeliverable += 1;
            if mark_str
                .as_ref()
                .is_none_or(|mark| deadline_str.as_str() > mark.as_str())
            {
                has_new_redeliverable = true;
            }
        }
    }

    tx.commit()?;

    let should_signal = !advisories.is_empty() || has_new_redeliverable;
    for sev in advisories {
        let _ = broadcast_tx.send(sev);
    }

    Ok((report, should_signal))
}

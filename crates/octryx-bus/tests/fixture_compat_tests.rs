use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use octryx_bus::{EventBus, ManualClock, SqliteBus, StateUpdate};
use octryx_core::api::AgentStateChangedPayload;
use octryx_core::{
    EventBuilder, EventId, Participant, RunId, SessionId, SessionState, StateChange, StateSource,
    Subject, SubjectFilter, TaskId, TaskStatus, transition,
};
use rusqlite::Connection;
use tempfile::TempDir;

fn ts(offset_ms: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap() + ChronoDuration::milliseconds(offset_ms)
}

fn fixture_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("v0_1_0_bus.db")
}

#[tokio::test]
async fn fixture_from_previous_rusqlite_opens_reads_and_writes_without_loss() {
    let source = fixture_path();
    assert!(source.exists(), "fixture ausente em '{}'", source.display());
    assert!(
        !source.with_file_name("v0_1_0_bus.db-wal").exists(),
        "fixture deve ser um arquivo único sem -wal"
    );
    assert!(
        !source.with_file_name("v0_1_0_bus.db-shm").exists(),
        "fixture deve ser um arquivo único sem -shm"
    );

    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("copy.db");
    std::fs::copy(&source, &db_path).unwrap();

    // Verifica integridade estrutural com a nova rusqlite/libsqlite3-sys.
    {
        let conn = Connection::open(&db_path).unwrap();
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");

        let user_version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(user_version, 3);

        let consumers: i64 = conn
            .query_row("SELECT COUNT(*) FROM consumers", [], |r| r.get(0))
            .unwrap();
        let pending: i64 = conn
            .query_row("SELECT COUNT(*) FROM pending", [], |r| r.get(0))
            .unwrap();
        let deferred: i64 = conn
            .query_row("SELECT COUNT(*) FROM inbox_deferred", [], |r| r.get(0))
            .unwrap();
        assert_eq!((consumers, pending, deferred), (1, 1, 2));
    }

    let clock = Arc::new(ManualClock::new(ts(1_000)));
    let task_id = TaskId::new("T-FIXTURE").unwrap();
    let session_id = SessionId::new("s-fixture").unwrap();
    let ev1_id = EventId::parse("01H00000000000000000000001").unwrap();
    let ev4_id = EventId::parse("01H00000000000000000000004").unwrap();
    let ev5_id = EventId::parse("01H00000000000000000000005").unwrap();
    let ev6_id = EventId::parse("01H00000000000000000000006").unwrap();

    let updated_task = {
        let bus = SqliteBus::open_with_clock(&db_path, clock.clone()).unwrap();

        // 1. Eventos preservados em ordem.
        let events = bus
            .list(&SubjectFilter::parse(">").unwrap(), Some(1), 50)
            .await
            .unwrap();
        assert_eq!(events.len(), 6);
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);
        assert_eq!(events[0].event.id, ev1_id);
        assert_eq!(events[4].event.id, ev5_id);
        assert_eq!(events[5].event.id, ev6_id);

        // 2. Task projetada intacta.
        let task_state = bus.get_task_state(&task_id).await.unwrap().unwrap();
        assert_eq!(task_state.revision, 1);
        assert_eq!(task_state.status, TaskStatus::Created);
        let contract = task_state.contract.as_ref().unwrap();
        assert_eq!(contract.repo, "example/repo");
        assert_eq!(contract.goal, "Validar compatibilidade da fixture SQLite");

        // 3. Sessão projetada intacta.
        let session = bus.get_session(&session_id).await.unwrap().unwrap();
        assert_eq!(session.profile, "example");
        assert_eq!(session.workdir, PathBuf::from("/example/work"));
        assert_eq!(session.state, SessionState::Idle);
        assert_eq!(session.pid, Some(1001));
        assert_eq!(session.ended_at, None);

        // 4. Consumidor, pendência e adiados intactos.
        assert_eq!(bus.count_unread("inbox-fixture").await.unwrap(), 2);
        let unread_ids = bus.unread_event_ids("inbox-fixture").await.unwrap();
        assert_eq!(unread_ids, vec![ev4_id, ev6_id]);

        let pending_events = bus.pending_inbox_events("inbox-fixture").await.unwrap();
        let pending_seqs: Vec<u64> = pending_events.iter().map(|e| e.seq).collect();
        assert_eq!(pending_seqs, vec![4, 5, 6]);

        // 5. Após o prazo de 30s, a pendência (seq 5) volta com attempt 2 antes dos adiados (4, 6).
        clock.advance_ms(30_000);
        let batch = bus
            .fetch("inbox-fixture", 10, Duration::ZERO)
            .await
            .unwrap();
        let got: Vec<(u64, u32)> = batch.iter().map(|d| (d.seq, d.attempt)).collect();
        assert_eq!(got, vec![(5, 2), (4, 1), (6, 1)]);

        for delivery in batch {
            bus.ack("inbox-fixture", delivery.seq).await.unwrap();
        }
        assert_eq!(bus.count_unread("inbox-fixture").await.unwrap(), 0);
        assert!(
            bus.pending_inbox_events("inbox-fixture")
                .await
                .unwrap()
                .is_empty()
        );

        // 6. Escrita após abertura: deduplicação antiga, novo evento, CAS de task e estado de sessão.
        let dup = bus.publish(events[0].event.clone()).await.unwrap();
        assert_eq!(dup.seq, 1);
        assert!(dup.duplicate);

        let assigned = transition(
            &task_state,
            TaskStatus::Assigned,
            &Participant::Core,
            ts(35_000),
        )
        .unwrap();
        let ev_assigned =
            EventBuilder::new(Subject::task(&task_id, "assigned").unwrap(), "assigned")
                .run_id(RunId::new("R-FIXTURE").unwrap())
                .task_id(task_id.clone())
                .build_with_source(Participant::Core, EventId::new(), ts(35_000));
        let tx = bus
            .transaction(
                vec![StateUpdate {
                    task_id: task_id.clone(),
                    expected_revision: 1,
                    new_state: assigned.clone(),
                }],
                vec![ev_assigned],
            )
            .await
            .unwrap();
        assert_eq!(tx.published.len(), 1);
        assert_eq!(tx.published[0].seq, 7);
        assert!(!tx.published[0].duplicate);

        let state_payload = AgentStateChangedPayload {
            from: SessionState::Idle,
            change: StateChange {
                state: SessionState::Busy,
                source: StateSource::Hook,
                detail: "escrito com nova rusqlite".to_string(),
            },
        };
        let ev_busy = EventBuilder::new(
            Subject::agent("s-fixture", "state_changed").unwrap(),
            "state_changed",
        )
        .run_id(RunId::new("R-FIXTURE").unwrap())
        .payload(serde_json::to_value(state_payload).unwrap())
        .build_with_source(Participant::Core, EventId::new(), ts(36_000));
        let pub_busy = bus.publish(ev_busy).await.unwrap();
        assert_eq!(pub_busy.seq, 8);
        assert!(!pub_busy.duplicate);

        assigned
    };

    // 7. Reabre para confirmar persistência das escritas.
    let bus2 = SqliteBus::open_with_clock(&db_path, clock).unwrap();
    let stored_task = bus2.get_task_state(&task_id).await.unwrap().unwrap();
    assert_eq!(stored_task, updated_task);

    let stored_session = bus2.get_session(&session_id).await.unwrap().unwrap();
    assert_eq!(stored_session.state, SessionState::Busy);

    let all_events = bus2
        .list(&SubjectFilter::parse(">").unwrap(), Some(1), 50)
        .await
        .unwrap();
    assert_eq!(all_events.len(), 8);
    assert_eq!(bus2.next_pending_deadline().await.unwrap(), None);
}

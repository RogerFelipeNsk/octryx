use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use futures::StreamExt;
use octryx_bus::{BusError, EventBus, ManualClock, SqliteBus, StateUpdate};
use octryx_core::{
    Event, EventBuilder, EventId, Limits, Participant, RunId, Subject, SubjectFilter, Task, TaskId,
    TaskState, TaskStatus, transition,
};
use tempfile::TempDir;

fn base_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap()
}

fn make_event(subject: &str, event_type: &str, payload: serde_json::Value) -> Event {
    EventBuilder::new(Subject::parse(subject).unwrap(), event_type)
        .payload(payload)
        .build_with_source(Participant::Core, EventId::new(), base_time())
}

fn sample_task(id: &str) -> Task {
    Task {
        id: TaskId::new(id).unwrap(),
        run_id: Some(RunId::new("R1").unwrap()),
        parent: None,
        assignee: None,
        repo: ".".to_string(),
        base_ref: "main".to_string(),
        base_ref_explicit: false,
        delivery: None,
        goal: "Testar bus".to_string(),
        context: None,
        acceptance: vec!["critério".to_string()],
        allowed_paths: vec!["src/**".to_string()],
        checks: vec![],
        limits: Limits::default(),
    }
}

#[tokio::test]
async fn publish_assigns_monotonic_seq_and_deduplicates_permanently() {
    let dir = TempDir::new().unwrap();
    let bus = SqliteBus::open(dir.path().join("octryx.db")).unwrap();

    let mut sub = bus
        .subscribe(SubjectFilter::parse("tasks.>").unwrap(), None)
        .await
        .unwrap();

    let ev1 = make_event("tasks.T1.created", "created", serde_json::json!({ "n": 1 }));
    let ev2 = make_event("tasks.T2.created", "created", serde_json::json!({ "n": 2 }));

    let p1 = bus.publish(ev1.clone()).await.unwrap();
    assert_eq!(p1.seq, 1);
    assert!(!p1.duplicate);

    let p2 = bus.publish(ev2.clone()).await.unwrap();
    assert_eq!(p2.seq, 2);
    assert!(!p2.duplicate);

    // Publicação duplicada do ev1: devolve seq original, duplicate = true, e não notifica assinantes.
    let dup = bus.publish(ev1.clone()).await.unwrap();
    assert_eq!(dup.seq, 1);
    assert!(dup.duplicate);

    let ev3 = make_event("tasks.T3.created", "created", serde_json::json!({ "n": 3 }));
    let p3 = bus.publish(ev3.clone()).await.unwrap();
    assert_eq!(p3.seq, 3);
    assert!(!p3.duplicate);

    let received_1 = sub.next().await.unwrap().unwrap();
    let received_2 = sub.next().await.unwrap().unwrap();
    let received_3 = sub.next().await.unwrap().unwrap();
    assert_eq!((received_1.seq, received_2.seq, received_3.seq), (1, 2, 3));
    assert_eq!(received_1.event.id, ev1.id);
    assert_eq!(received_2.event.id, ev2.id);
    assert_eq!(received_3.event.id, ev3.id);

    let listed = bus
        .list(&SubjectFilter::parse(">").unwrap(), Some(1), 10)
        .await
        .unwrap();
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0].seq, 1);
    assert_eq!(listed[1].seq, 2);
    assert_eq!(listed[2].seq, 3);
}

#[tokio::test]
async fn subscribe_backfill_plus_live_concurrent_no_gaps_no_duplicates() {
    let dir = TempDir::new().unwrap();
    let bus = SqliteBus::open(dir.path().join("octryx.db")).unwrap();

    // Histórico inicial (1..=30)
    for i in 1..=30_u64 {
        bus.publish(make_event(
            "tasks.T1.progress",
            "progress",
            serde_json::json!({ "i": i }),
        ))
        .await
        .unwrap();
    }

    let bus_pub = bus.clone();
    let pub_handle = tokio::spawn(async move {
        for i in 31..=100_u64 {
            bus_pub
                .publish(make_event(
                    "tasks.T1.progress",
                    "progress",
                    serde_json::json!({ "i": i }),
                ))
                .await
                .unwrap();
        }
    });

    let mut sub = bus
        .subscribe(SubjectFilter::parse("tasks.T1.*").unwrap(), Some(1))
        .await
        .unwrap();

    let mut seen = Vec::with_capacity(100);
    for _ in 0..100 {
        let item = tokio::time::timeout(Duration::from_secs(5), sub.next())
            .await
            .expect("timeout aguardando evento no subscribe")
            .unwrap()
            .unwrap();
        seen.push(item.seq);
    }

    pub_handle.await.unwrap();

    let expected: Vec<u64> = (1..=100).collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn subscribe_recovers_from_broadcast_lag_without_losing_events() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    // Capacidade minúscula (4) para forçar RecvError::Lagged com facilidade.
    let bus = SqliteBus::open_with_options(dir.path().join("octryx.db"), clock, 4).unwrap();

    let mut sub = bus
        .subscribe(SubjectFilter::parse("tasks.>").unwrap(), Some(1))
        .await
        .unwrap();

    // Publica 30 eventos antes de consumir qualquer item do stream -> força lag no broadcast.
    for i in 1..=30_u64 {
        bus.publish(make_event(
            "tasks.T1.step",
            "step",
            serde_json::json!({ "i": i }),
        ))
        .await
        .unwrap();
    }

    let mut received_seqs = Vec::with_capacity(30);
    for _ in 0..30 {
        let ev = tokio::time::timeout(Duration::from_secs(5), sub.next())
            .await
            .expect("timeout recuperando lag")
            .unwrap()
            .unwrap();
        received_seqs.push(ev.seq);
    }

    let expected: Vec<u64> = (1..=30).collect();
    assert_eq!(received_seqs, expected);
}

#[tokio::test]
async fn transaction_cas_commits_atomically_and_rolls_back_on_conflict() {
    let dir = TempDir::new().unwrap();
    let bus = SqliteBus::open(dir.path().join("octryx.db")).unwrap();

    let task = sample_task("T-CAS");
    let created = TaskState::create(task.clone(), &Participant::Core, base_time()).unwrap();
    let ev_created = EventBuilder::new(Subject::task(&task.id, "created").unwrap(), "created")
        .task_id(task.id.clone())
        .payload(serde_json::to_value(&task).unwrap())
        .build_with_source(Participant::Core, EventId::new(), base_time());

    // Sucesso inicial: expected_revision = 0 -> grava estado rev 1 e evento.
    let tx_ok = bus
        .transaction(
            vec![StateUpdate {
                task_id: task.id.clone(),
                expected_revision: 0,
                new_state: created.clone(),
            }],
            vec![ev_created],
        )
        .await
        .unwrap();
    assert_eq!(tx_ok.published.len(), 1);
    assert_eq!(tx_ok.published[0].seq, 1);

    // Conflito de CAS: tenta atualizar esperando revision 99 (atual é 1).
    let assigned = transition(
        &created,
        TaskStatus::Assigned,
        &Participant::Core,
        base_time(),
    )
    .unwrap();
    let ev_assigned = EventBuilder::new(Subject::task(&task.id, "assigned").unwrap(), "assigned")
        .task_id(task.id.clone())
        .build_with_source(Participant::Core, EventId::new(), base_time());

    let err = bus
        .transaction(
            vec![StateUpdate {
                task_id: task.id.clone(),
                expected_revision: 99,
                new_state: assigned.clone(),
            }],
            vec![ev_assigned],
        )
        .await
        .unwrap_err();

    assert!(matches!(
        err,
        BusError::CasConflict {
            expected: 99,
            actual: Some(1),
            ..
        }
    ));

    // Estado e log não podem ter sido alterados pelo conflito.
    let stored = bus.get_task_state(&task.id).await.unwrap().unwrap();
    assert_eq!(stored.status, TaskStatus::Created);
    assert_eq!(stored.revision, 1);

    let events = bus
        .list(&SubjectFilter::parse(">").unwrap(), Some(1), 50)
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn reopen_preserves_log_seq_and_task_state() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("octryx.db");

    let task = sample_task("T-REOPEN");
    let created = TaskState::create(task.clone(), &Participant::Core, base_time()).unwrap();
    let ev1 = EventBuilder::new(Subject::task(&task.id, "created").unwrap(), "created")
        .task_id(task.id.clone())
        .build_with_source(Participant::Core, EventId::new(), base_time());

    {
        let bus = SqliteBus::open(&db_path).unwrap();
        bus.transaction(
            vec![StateUpdate {
                task_id: task.id.clone(),
                expected_revision: 0,
                new_state: created.clone(),
            }],
            vec![ev1.clone()],
        )
        .await
        .unwrap();
    }

    // Reabre o banco simulando reinício do daemon.
    let bus2 = SqliteBus::open(&db_path).unwrap();
    let loaded = bus2.get_task_state(&task.id).await.unwrap().unwrap();
    assert_eq!(loaded, created);

    // Publicar ev1 de novo após reinício ainda deduplica!
    let dup = bus2.publish(ev1).await.unwrap();
    assert_eq!(dup.seq, 1);
    assert!(dup.duplicate);

    // Novo evento continua em seq = 2.
    let ev2 = make_event(
        "tasks.T-REOPEN.assigned",
        "assigned",
        serde_json::Value::Null,
    );
    let p2 = bus2.publish(ev2).await.unwrap();
    assert_eq!(p2.seq, 2);
    assert!(!p2.duplicate);
}

#[tokio::test]
async fn filters_with_star_and_gt_work_in_list_and_subscribe() {
    let dir = TempDir::new().unwrap();
    let bus = SqliteBus::open(dir.path().join("octryx.db")).unwrap();

    bus.publish(make_event(
        "tasks.T1.created",
        "created",
        serde_json::Value::Null,
    ))
    .await
    .unwrap();
    bus.publish(make_event(
        "tasks.T1.checks.failed",
        "checks.failed",
        serde_json::Value::Null,
    ))
    .await
    .unwrap();
    bus.publish(make_event("msgs.lead", "msg", serde_json::Value::Null))
        .await
        .unwrap();
    bus.publish(make_event(
        "tasks.T2.created",
        "created",
        serde_json::Value::Null,
    ))
    .await
    .unwrap();

    // '*' casa exatamente um token
    let star = bus
        .list(
            &SubjectFilter::parse("tasks.*.created").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(star.len(), 2);
    assert_eq!(star[0].event.subject.as_str(), "tasks.T1.created");
    assert_eq!(star[1].event.subject.as_str(), "tasks.T2.created");

    // '>' casa um ou mais tokens
    let mut sub = bus
        .subscribe(SubjectFilter::parse("tasks.T1.>").unwrap(), Some(1))
        .await
        .unwrap();
    let first = sub.next().await.unwrap().unwrap();
    let second = sub.next().await.unwrap().unwrap();
    assert_eq!(first.event.subject.as_str(), "tasks.T1.created");
    assert_eq!(second.event.subject.as_str(), "tasks.T1.checks.failed");
}

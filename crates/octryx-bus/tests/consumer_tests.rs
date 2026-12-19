use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use octryx_bus::{BusError, EventBus, ManualClock, SqliteBus};
use octryx_core::{Event, EventBuilder, EventId, Participant, Subject, SubjectFilter};
use tempfile::TempDir;

fn base_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap()
}

fn make_event(subject: &str, event_type: &str, n: u64) -> Event {
    EventBuilder::new(Subject::parse(subject).unwrap(), event_type)
        .payload(serde_json::json!({ "n": n }))
        .build_with_source(Participant::Core, EventId::new(), base_time())
}

#[tokio::test]
async fn fetch_and_ack_prevents_redelivery() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();

    bus.ensure_consumer(
        "inbox-codex",
        SubjectFilter::parse("msgs.codex").unwrap(),
        Duration::from_secs(30),
        3,
    )
    .await
    .unwrap();

    // Confirmar mesma configuração é idempotente; mudar qualquer parâmetro é erro explícito.
    bus.ensure_consumer(
        "inbox-codex",
        SubjectFilter::parse("msgs.codex").unwrap(),
        Duration::from_secs(30),
        3,
    )
    .await
    .unwrap();
    assert!(matches!(
        bus.ensure_consumer(
            "inbox-codex",
            SubjectFilter::parse("msgs.other").unwrap(),
            Duration::from_secs(30),
            3,
        )
        .await,
        Err(BusError::ConsumerConfigMismatch { .. })
    ));

    let p = bus
        .publish(make_event("msgs.codex", "msg", 1))
        .await
        .unwrap();

    let batch = bus.fetch("inbox-codex", 10, Duration::ZERO).await.unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].seq, p.seq);
    assert_eq!(batch[0].attempt, 1);

    bus.ack("inbox-codex", p.seq).await.unwrap();

    // Mesmo avançando muito além de ack_wait, não volta.
    clock.advance_ms(120_000);
    let after = bus.fetch("inbox-codex", 10, Duration::ZERO).await.unwrap();
    assert!(after.is_empty());
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
}

#[tokio::test]
async fn unacked_delivery_is_redelivered_after_ack_wait_with_attempt_2() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();

    bus.ensure_consumer(
        "core",
        SubjectFilter::parse("tasks.>").unwrap(),
        Duration::from_secs(10),
        3,
    )
    .await
    .unwrap();

    let p1 = bus
        .publish(make_event("tasks.T1.submitted", "submitted", 1))
        .await
        .unwrap();

    let first = bus.fetch("core", 10, Duration::ZERO).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].attempt, 1);

    // Antes de vencer o prazo: não reentrega.
    clock.advance_ms(9_999);
    assert!(
        bus.fetch("core", 10, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );

    // Publica um novo evento para garantir que reentregas vencidas vêm antes de novos eventos.
    let p2 = bus
        .publish(make_event("tasks.T2.submitted", "submitted", 2))
        .await
        .unwrap();

    // Passa do prazo de 10s -> p1 volta com attempt = 2 antes de p2 (attempt = 1).
    clock.advance_ms(1);
    let second = bus.fetch("core", 10, Duration::ZERO).await.unwrap();
    assert_eq!(second.len(), 2);
    assert_eq!((second[0].seq, second[0].attempt), (p1.seq, 2));
    assert_eq!((second[1].seq, second[1].attempt), (p2.seq, 1));
}

#[tokio::test]
async fn nak_with_delay_schedules_redelivery_after_delay() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();

    bus.ensure_consumer(
        "checks",
        SubjectFilter::parse("tasks.*.submitted").unwrap(),
        Duration::from_secs(30),
        3,
    )
    .await
    .unwrap();

    let p = bus
        .publish(make_event("tasks.T1.submitted", "submitted", 1))
        .await
        .unwrap();

    let d1 = bus.fetch("checks", 10, Duration::ZERO).await.unwrap();
    assert_eq!(d1.len(), 1);

    bus.nak("checks", p.seq, Duration::from_secs(5))
        .await
        .unwrap();

    clock.advance_ms(4_999);
    assert!(
        bus.fetch("checks", 10, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );

    clock.advance_ms(1);
    let d2 = bus.fetch("checks", 10, Duration::ZERO).await.unwrap();
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].seq, p.seq);
    assert_eq!(d2[0].attempt, 2);
}

#[tokio::test]
async fn exceeding_max_deliver_emits_single_advisory_and_stops_deliveries() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();

    bus.ensure_consumer(
        "worker",
        SubjectFilter::parse("tasks.>").unwrap(),
        Duration::from_secs(10),
        2,
    )
    .await
    .unwrap();

    let orig = bus
        .publish(make_event("tasks.T1.started", "started", 1))
        .await
        .unwrap();

    // Tentativa 1
    let d1 = bus.fetch("worker", 10, Duration::ZERO).await.unwrap();
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].attempt, 1);

    // Tentativa 2 (última permitida para max_deliver = 2)
    clock.advance_ms(10_000);
    let d2 = bus.fetch("worker", 10, Duration::ZERO).await.unwrap();
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].attempt, 2);

    // Estoura prazo após tentativa 2 -> process_expired gera exatamente 1 advisory e para entregas.
    clock.advance_ms(10_000);
    assert!(bus.next_pending_deadline().await.unwrap().is_some());
    let report1 = bus.process_expired().await.unwrap();
    assert_eq!(report1.max_deliver_exceeded, 1);
    assert_eq!(report1.redeliverable, 0);

    // Chamadas subsequentes de fetch e process_expired não reentregam nem duplicam advisory.
    assert!(
        bus.fetch("worker", 10, Duration::ZERO)
            .await
            .unwrap()
            .is_empty()
    );
    let report2 = bus.process_expired().await.unwrap();
    assert_eq!(report2.max_deliver_exceeded, 0);
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);

    let advisories = bus
        .list(
            &SubjectFilter::parse("advisories.consumer.max_deliveries").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(advisories.len(), 1);
    assert_eq!(advisories[0].event.source, Participant::Core);
    assert_eq!(advisories[0].event.payload["consumer"], "worker");
    assert_eq!(advisories[0].event.payload["seq"], orig.seq);
    assert_eq!(advisories[0].event.payload["attempts"], 2);
}

#[tokio::test]
async fn two_consumers_have_independent_filters_and_cursors() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock).unwrap();

    bus.ensure_consumer(
        "inbox-lead",
        SubjectFilter::parse("msgs.lead").unwrap(),
        Duration::from_secs(30),
        3,
    )
    .await
    .unwrap();
    bus.ensure_consumer(
        "inbox-codex",
        SubjectFilter::parse("msgs.codex-1").unwrap(),
        Duration::from_secs(30),
        3,
    )
    .await
    .unwrap();

    let p_lead_1 = bus
        .publish(make_event("msgs.lead", "msg", 1))
        .await
        .unwrap();
    let p_codex = bus
        .publish(make_event("msgs.codex-1", "msg", 2))
        .await
        .unwrap();
    let p_lead_2 = bus
        .publish(make_event("msgs.lead", "msg", 3))
        .await
        .unwrap();

    // Lead lê só 1 por vez, provando cursor independente.
    let l1 = bus.fetch("inbox-lead", 1, Duration::ZERO).await.unwrap();
    assert_eq!(l1.len(), 1);
    assert_eq!(l1[0].seq, p_lead_1.seq);

    let c1 = bus.fetch("inbox-codex", 10, Duration::ZERO).await.unwrap();
    assert_eq!(c1.len(), 1);
    assert_eq!(c1[0].seq, p_codex.seq);

    let l2 = bus.fetch("inbox-lead", 10, Duration::ZERO).await.unwrap();
    assert_eq!(l2.len(), 1);
    assert_eq!(l2[0].seq, p_lead_2.seq);
}

#[tokio::test]
async fn reopen_preserves_pending_redeliveries_and_cursor() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("octryx.db");
    let clock = Arc::new(ManualClock::new(base_time()));

    let (s1, s2, s3) = {
        let bus = SqliteBus::open_with_clock(&db_path, clock.clone()).unwrap();
        bus.ensure_consumer(
            "core",
            SubjectFilter::parse("tasks.>").unwrap(),
            Duration::from_secs(15),
            3,
        )
        .await
        .unwrap();

        let p1 = bus
            .publish(make_event("tasks.T1.created", "created", 1))
            .await
            .unwrap();
        let p2 = bus
            .publish(make_event("tasks.T2.created", "created", 2))
            .await
            .unwrap();

        // Entrega p1 e p2; faz ack só de p1 (p2 fica pendente sem ack).
        let got = bus.fetch("core", 10, Duration::ZERO).await.unwrap();
        assert_eq!(got.len(), 2);
        bus.ack("core", p1.seq).await.unwrap();

        // Publica p3 sem buscar ainda.
        let p3 = bus
            .publish(make_event("tasks.T3.created", "created", 3))
            .await
            .unwrap();

        (p1.seq, p2.seq, p3.seq)
    };

    // Simula reinício reabrindo o banco com o mesmo clock avançado.
    let bus2 = SqliteBus::open_with_clock(&db_path, clock.clone()).unwrap();
    bus2.ensure_consumer(
        "core",
        SubjectFilter::parse("tasks.>").unwrap(),
        Duration::from_secs(15),
        3,
    )
    .await
    .unwrap();

    // Antes do ack_wait: entrega só o novo evento p3 (não reentrega p1 nem p2 ainda).
    let before_deadline = bus2.fetch("core", 10, Duration::ZERO).await.unwrap();
    assert_eq!(before_deadline.len(), 1);
    assert_eq!(
        (before_deadline[0].seq, before_deadline[0].attempt),
        (s3, 1)
    );
    bus2.ack("core", s3).await.unwrap();

    // Após ack_wait: apenas p2 (sem ack) volta com attempt = 2; p1 e p3 não voltam.
    clock.advance_ms(15_000);
    let after_deadline = bus2.fetch("core", 10, Duration::ZERO).await.unwrap();
    assert_eq!(after_deadline.len(), 1);
    assert_eq!((after_deadline[0].seq, after_deadline[0].attempt), (s2, 2));
    assert_ne!(after_deadline[0].seq, s1);
}

#[tokio::test]
async fn blocked_fetch_wakes_immediately_on_matching_publish() {
    let dir = TempDir::new().unwrap();
    let bus = SqliteBus::open(dir.path().join("octryx.db")).unwrap();

    bus.ensure_consumer(
        "live",
        SubjectFilter::parse("msgs.human").unwrap(),
        Duration::from_secs(30),
        3,
    )
    .await
    .unwrap();

    let bus_pub = bus.clone();
    let start = Instant::now();
    let fetcher =
        tokio::spawn(async move { bus.fetch("live", 5, Duration::from_secs(10)).await.unwrap() });

    // Pequeno cede ao executor para o fetcher entrar no await do watch.
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(20)).await;

    let published = bus_pub
        .publish(make_event("msgs.human", "msg", 42))
        .await
        .unwrap();

    let delivered = fetcher.await.unwrap();
    let elapsed = start.elapsed();

    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].seq, published.seq);
    assert!(
        elapsed < Duration::from_secs(1),
        "fetch demorou {elapsed:?}, deveria acordar por notificação"
    );
}

#[tokio::test]
async fn fetch_correlated_skips_unrelated_and_preserves_them_in_order() {
    let dir = TempDir::new().unwrap();
    let bus = SqliteBus::open(dir.path().join("octryx.db")).unwrap();

    bus.ensure_consumer(
        "inbox-worker",
        SubjectFilter::parse("msgs.worker").unwrap(),
        Duration::from_secs(30),
        5,
    )
    .await
    .unwrap();

    let q_id = EventId::new();
    let p_unrelated_1 = bus
        .publish(make_event("msgs.worker", "msg", 1))
        .await
        .unwrap();

    let reply_ev = EventBuilder::new(Subject::parse("msgs.worker").unwrap(), "msg")
        .correlation_id(q_id)
        .causation_id(q_id)
        .depth(1)
        .payload(serde_json::json!({ "n": 2 }))
        .build_with_source(
            Participant::Agent("lead".into()),
            EventId::new(),
            base_time(),
        );
    let reply_id = reply_ev.id;
    let p_reply = bus.publish(reply_ev).await.unwrap();

    let p_unrelated_2 = bus
        .publish(make_event("msgs.worker", "msg", 3))
        .await
        .unwrap();

    assert_eq!(bus.count_unread("inbox-worker").await.unwrap(), 3);

    let got_corr = bus
        .fetch_correlated("inbox-worker", Some(q_id), 10, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(got_corr.len(), 1);
    assert_eq!(got_corr[0].seq, p_reply.seq);
    assert_eq!(got_corr[0].event.id, reply_id);

    // As duas mensagens não relacionadas continuam contadas como não lidas e vêm em ordem.
    assert_eq!(bus.count_unread("inbox-worker").await.unwrap(), 2);

    let rest = bus.fetch("inbox-worker", 10, Duration::ZERO).await.unwrap();
    assert_eq!(rest.len(), 2);
    assert_eq!(rest[0].seq, p_unrelated_1.seq);
    assert_eq!(rest[1].seq, p_unrelated_2.seq);
    assert_eq!(bus.count_unread("inbox-worker").await.unwrap(), 0);

    let looked_up = bus.get_event_by_id(&reply_id).await.unwrap().unwrap();
    assert_eq!(looked_up.seq, p_reply.seq);
    assert_eq!(looked_up.event.correlation_id, Some(q_id));
}

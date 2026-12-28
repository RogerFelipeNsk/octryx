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

#[tokio::test]
async fn expired_delivery_signals_once_per_deadline() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();
    let pending_rx = bus.subscribe_pending_changes();

    bus.ensure_consumer(
        "c1",
        SubjectFilter::parse("msgs.c1").unwrap(),
        Duration::from_secs(10),
        5,
    )
    .await
    .unwrap();
    bus.publish(make_event("msgs.c1", "msg", 1)).await.unwrap();
    let d1 = bus.fetch("c1", 1, Duration::ZERO).await.unwrap();
    assert_eq!(d1.len(), 1);

    clock.advance_ms(10_000);
    let before = *pending_rx.borrow();
    assert!(bus.next_pending_deadline().await.unwrap().is_some());

    let report1 = bus.process_expired().await.unwrap();
    assert_eq!(report1.redeliverable, 1);
    assert_eq!(report1.max_deliver_exceeded, 0);
    let after_first = *pending_rx.borrow();
    assert!(
        after_first > before,
        "primeiro vencimento deveria sinalizar mudança de pendências"
    );

    // Após processar, não há prazo posterior à marca e repetir process_expired não sinaliza.
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
    let report2 = bus.process_expired().await.unwrap();
    assert_eq!(report2.redeliverable, 1);
    assert_eq!(report2.max_deliver_exceeded, 0);
    assert_eq!(
        *pending_rx.borrow(),
        after_first,
        "vencimento já processado não deveria sinalizar de novo"
    );

    // Mesmo avançando o relógio sem novo prazo, continua silencioso.
    clock.advance_ms(5_000);
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
    let report3 = bus.process_expired().await.unwrap();
    assert_eq!(report3.redeliverable, 1);
    assert_eq!(*pending_rx.borrow(), after_first);
}

#[tokio::test]
async fn deadline_expiring_between_queries_is_not_lost() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();
    let pending_rx = bus.subscribe_pending_changes();

    bus.ensure_consumer(
        "c-fast",
        SubjectFilter::parse("msgs.fast").unwrap(),
        Duration::from_secs(10),
        5,
    )
    .await
    .unwrap();
    bus.ensure_consumer(
        "c-later",
        SubjectFilter::parse("msgs.later").unwrap(),
        Duration::from_secs(20),
        5,
    )
    .await
    .unwrap();

    bus.publish(make_event("msgs.fast", "msg", 1))
        .await
        .unwrap();
    bus.publish(make_event("msgs.later", "msg", 2))
        .await
        .unwrap();
    assert_eq!(
        bus.fetch("c-fast", 1, Duration::ZERO).await.unwrap().len(),
        1
    );
    assert_eq!(
        bus.fetch("c-later", 1, Duration::ZERO).await.unwrap().len(),
        1
    );

    // Processa o primeiro prazo em t + 10s; a marca avança para t + 10s.
    clock.advance_ms(10_000);
    let r1 = bus.process_expired().await.unwrap();
    assert_eq!(r1.redeliverable, 1);
    let v_after_first = *pending_rx.borrow();

    // O segundo prazo (t + 20s) vence entre duas consultas antes do process_expired.
    let dl = bus.next_pending_deadline().await.unwrap();
    assert_eq!(dl, Some(base_time() + chrono::Duration::seconds(20)));
    clock.advance_ms(15_000);
    assert_eq!(
        bus.next_pending_deadline().await.unwrap(),
        Some(base_time() + chrono::Duration::seconds(20))
    );

    let r2 = bus.process_expired().await.unwrap();
    assert_eq!(r2.redeliverable, 2);
    assert!(
        *pending_rx.borrow() > v_after_first,
        "prazo que venceu entre duas consultas deveria sinalizar"
    );
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
}

#[tokio::test]
async fn nak_zero_delay_after_watermark_signals_and_emits_advisory_at_max_deliver() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();
    let pending_rx = bus.subscribe_pending_changes();

    bus.ensure_consumer(
        "c-retry",
        SubjectFilter::parse("msgs.retry").unwrap(),
        Duration::from_secs(10),
        3,
    )
    .await
    .unwrap();
    bus.ensure_consumer(
        "c-max",
        SubjectFilter::parse("msgs.max").unwrap(),
        Duration::from_secs(10),
        1,
    )
    .await
    .unwrap();

    let p_retry = bus
        .publish(make_event("msgs.retry", "msg", 1))
        .await
        .unwrap();
    let p_max = bus.publish(make_event("msgs.max", "msg", 2)).await.unwrap();
    assert_eq!(
        bus.fetch("c-retry", 1, Duration::ZERO).await.unwrap().len(),
        1
    );
    assert_eq!(
        bus.fetch("c-max", 1, Duration::ZERO).await.unwrap().len(),
        1
    );

    // Avança a marca para o instante atual (com sub-microssegundos não nulos para testar truncamento).
    clock.set(base_time() + chrono::Duration::nanoseconds(750));
    let _ = bus.process_expired().await.unwrap();
    assert!(bus.next_pending_deadline().await.unwrap().is_some());

    // 1) nak com delay 0 em item reentregável recua a marca e gera novo sinal no process_expired.
    let v_before_nak = *pending_rx.borrow();
    bus.nak("c-retry", p_retry.seq, Duration::ZERO)
        .await
        .unwrap();
    let v_after_nak = *pending_rx.borrow();
    assert!(v_after_nak > v_before_nak);
    assert_eq!(
        bus.next_pending_deadline().await.unwrap(),
        Some(base_time())
    );

    let r_retry = bus.process_expired().await.unwrap();
    assert_eq!(r_retry.redeliverable, 1);
    assert_eq!(r_retry.max_deliver_exceeded, 0);
    assert!(
        *pending_rx.borrow() > v_after_nak,
        "process_expired após nak(0) deveria gerar novo sinal"
    );
    assert_eq!(
        bus.next_pending_deadline().await.unwrap(),
        Some(base_time() + chrono::Duration::seconds(10))
    );

    // 2) nak com delay 0 em item no limite max_deliver expõe prazo e emite advisory.
    let v_before_max_nak = *pending_rx.borrow();
    bus.nak("c-max", p_max.seq, Duration::ZERO).await.unwrap();
    let v_after_max_nak = *pending_rx.borrow();
    assert!(v_after_max_nak > v_before_max_nak);
    assert_eq!(
        bus.next_pending_deadline().await.unwrap(),
        Some(base_time())
    );

    let r_max = bus.process_expired().await.unwrap();
    assert_eq!(r_max.max_deliver_exceeded, 1);
    assert!(*pending_rx.borrow() > v_after_max_nak);

    let advisories = bus
        .list(
            &SubjectFilter::parse("advisories.consumer.max_deliveries").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(advisories.len(), 1);
    assert_eq!(advisories[0].event.payload["consumer"], "c-max");
    assert_eq!(advisories[0].event.payload["seq"], p_max.seq);
    assert_eq!(advisories[0].event.payload["attempts"], 1);
}

#[tokio::test]
async fn clock_moving_backwards_does_not_lose_deadline() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(
        base_time() + chrono::Duration::seconds(30),
    ));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();
    let pending_rx = bus.subscribe_pending_changes();

    bus.ensure_consumer(
        "c-back",
        SubjectFilter::parse("msgs.back").unwrap(),
        Duration::from_secs(5),
        5,
    )
    .await
    .unwrap();

    // Avança a marca até t + 30s.
    let _ = bus.process_expired().await.unwrap();

    // Relógio recua para t; fetch grava prazo em t + 5s (<= marca t + 30s).
    clock.set(base_time());
    bus.publish(make_event("msgs.back", "msg", 1))
        .await
        .unwrap();
    let got = bus.fetch("c-back", 1, Duration::ZERO).await.unwrap();
    assert_eq!(got.len(), 1);

    let expected_dl = base_time() + chrono::Duration::seconds(5);
    assert_eq!(
        bus.next_pending_deadline().await.unwrap(),
        Some(expected_dl)
    );

    let v_before = *pending_rx.borrow();
    clock.set(expected_dl);
    let report = bus.process_expired().await.unwrap();
    assert_eq!(report.redeliverable, 1);
    assert!(
        *pending_rx.borrow() > v_before,
        "prazo gravado após recuo do relógio deveria sinalizar ao vencer"
    );
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
}

#[tokio::test]
async fn expired_delivery_remains_fetchable_after_watermark() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();

    bus.ensure_consumer(
        "c-fetch",
        SubjectFilter::parse("msgs.fetch").unwrap(),
        Duration::from_secs(10),
        3,
    )
    .await
    .unwrap();

    let p = bus
        .publish(make_event("msgs.fetch", "msg", 1))
        .await
        .unwrap();
    let first = bus.fetch("c-fetch", 1, Duration::ZERO).await.unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].attempt, 1);

    clock.advance_ms(10_000);
    let report = bus.process_expired().await.unwrap();
    assert_eq!(report.redeliverable, 1);
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);

    // Mesmo escondido da próxima consulta de prazo, o item segue disponível para fetch.
    let second = bus.fetch("c-fetch", 1, Duration::ZERO).await.unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].seq, p.seq);
    assert_eq!(second[0].attempt, 2);
}

#[tokio::test]
async fn reopening_db_signals_expired_delivery_once_again() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("octryx.db");
    let clock = Arc::new(ManualClock::new(base_time()));

    {
        let bus = SqliteBus::open_with_clock(&db_path, clock.clone()).unwrap();
        let pending_rx = bus.subscribe_pending_changes();
        bus.ensure_consumer(
            "c-reopen",
            SubjectFilter::parse("msgs.reopen").unwrap(),
            Duration::from_secs(10),
            5,
        )
        .await
        .unwrap();
        bus.publish(make_event("msgs.reopen", "msg", 1))
            .await
            .unwrap();
        assert_eq!(
            bus.fetch("c-reopen", 1, Duration::ZERO)
                .await
                .unwrap()
                .len(),
            1
        );

        clock.advance_ms(10_000);
        let v0 = *pending_rx.borrow();
        let _ = bus.process_expired().await.unwrap();
        let v1 = *pending_rx.borrow();
        assert!(v1 > v0);
        assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
        let _ = bus.process_expired().await.unwrap();
        assert_eq!(*pending_rx.borrow(), v1);
    }

    // Reabre o banco: marca começa vazia, então entrega antiga sinaliza mais uma vez.
    let bus2 = SqliteBus::open_with_clock(&db_path, clock).unwrap();
    let pending_rx2 = bus2.subscribe_pending_changes();
    assert_eq!(
        bus2.next_pending_deadline().await.unwrap(),
        Some(base_time() + chrono::Duration::seconds(10))
    );

    let w0 = *pending_rx2.borrow();
    let report1 = bus2.process_expired().await.unwrap();
    assert_eq!(report1.redeliverable, 1);
    let w1 = *pending_rx2.borrow();
    assert!(w1 > w0);

    assert_eq!(bus2.next_pending_deadline().await.unwrap(), None);
    let report2 = bus2.process_expired().await.unwrap();
    assert_eq!(report2.redeliverable, 1);
    assert_eq!(*pending_rx2.borrow(), w1);
}

#[tokio::test]
async fn submicrosecond_deadline_does_not_cause_duplicate_signal() {
    let dir = TempDir::new().unwrap();
    let start = base_time() + chrono::Duration::nanoseconds(700);
    let clock = Arc::new(ManualClock::new(start));
    let bus = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();
    let pending_rx = bus.subscribe_pending_changes();

    bus.ensure_consumer(
        "c-subus",
        SubjectFilter::parse("msgs.subus").unwrap(),
        Duration::from_secs(10),
        5,
    )
    .await
    .unwrap();
    bus.publish(make_event("msgs.subus", "msg", 1))
        .await
        .unwrap();
    assert_eq!(
        bus.fetch("c-subus", 1, Duration::ZERO).await.unwrap().len(),
        1
    );

    // O prazo gravado foi truncado para base_time() + 10s (sem os 700 ns).
    let expected_dl = base_time() + chrono::Duration::seconds(10);
    assert_eq!(
        bus.next_pending_deadline().await.unwrap(),
        Some(expected_dl)
    );

    // Processa exatamente no prazo truncado; depois avança 900 ns (ainda no mesmo microssegundo).
    clock.set(expected_dl);
    let v0 = *pending_rx.borrow();
    let r1 = bus.process_expired().await.unwrap();
    assert_eq!(r1.redeliverable, 1);
    let v1 = *pending_rx.borrow();
    assert!(v1 > v0);

    clock.set(expected_dl + chrono::Duration::nanoseconds(900));
    assert_eq!(bus.next_pending_deadline().await.unwrap(), None);
    let _ = bus.process_expired().await.unwrap();
    assert_eq!(*pending_rx.borrow(), v1);
}

fn table_count(conn: &rusqlite::Connection, table: &str, col: &str, consumer: &str) -> i64 {
    conn.query_row(
        &format!("SELECT COUNT(*) FROM {table} WHERE {col} = ?1"),
        rusqlite::params![consumer],
        |r| r.get(0),
    )
    .unwrap()
}

#[tokio::test]
async fn remove_consumers_deletes_only_requested_and_preserves_events() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("octryx.db");
    let clock = Arc::new(ManualClock::new(base_time()));
    let bus = SqliteBus::open_with_clock(&db_path, clock).unwrap();
    let pending_rx = bus.subscribe_pending_changes();

    for name in ["c-del-1", "c-del-2", "c-keep"] {
        bus.ensure_consumer(
            name,
            SubjectFilter::parse("msgs.>").unwrap(),
            Duration::from_secs(60),
            5,
        )
        .await
        .unwrap();
    }

    let corr_id = EventId::new();
    let ev_deferred = make_event("msgs.a", "msg", 1);
    let ev_matched = EventBuilder::new(Subject::parse("msgs.b").unwrap(), "msg")
        .correlation_id(corr_id)
        .payload(serde_json::json!({ "n": 2 }))
        .build_with_source(Participant::Core, EventId::new(), base_time());
    bus.publish(ev_deferred).await.unwrap();
    bus.publish(ev_matched).await.unwrap();

    // c-del-1 e c-keep ficam com linha em pending e em inbox_deferred; c-del-2 fica com pending.
    assert_eq!(
        bus.fetch_correlated("c-del-1", Some(corr_id), 10, Duration::ZERO)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        bus.fetch_correlated("c-keep", Some(corr_id), 10, Duration::ZERO)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        bus.fetch("c-del-2", 10, Duration::ZERO)
            .await
            .unwrap()
            .len(),
        2
    );

    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let events_before: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(table_count(&conn, "consumers", "name", "c-del-1"), 1);
    assert_eq!(table_count(&conn, "pending", "consumer", "c-del-1"), 1);
    assert_eq!(
        table_count(&conn, "inbox_deferred", "consumer", "c-del-1"),
        1
    );
    assert_eq!(table_count(&conn, "pending", "consumer", "c-del-2"), 2);
    assert_eq!(table_count(&conn, "consumers", "name", "c-keep"), 1);
    assert_eq!(table_count(&conn, "pending", "consumer", "c-keep"), 1);
    assert_eq!(
        table_count(&conn, "inbox_deferred", "consumer", "c-keep"),
        1
    );

    let v0 = *pending_rx.borrow();
    let removed = bus
        .remove_consumers(&[
            "c-inexistente".to_string(),
            "c-del-1".to_string(),
            "c-del-2".to_string(),
        ])
        .await
        .unwrap();
    assert_eq!(removed, 2);
    let v1 = *pending_rx.borrow();
    assert!(v1 > v0, "remoção deve sinalizar mudança de pendências");

    for gone in ["c-del-1", "c-del-2"] {
        assert_eq!(table_count(&conn, "consumers", "name", gone), 0);
        assert_eq!(table_count(&conn, "pending", "consumer", gone), 0);
        assert_eq!(table_count(&conn, "inbox_deferred", "consumer", gone), 0);
    }
    assert_eq!(table_count(&conn, "consumers", "name", "c-keep"), 1);
    assert_eq!(table_count(&conn, "pending", "consumer", "c-keep"), 1);
    assert_eq!(
        table_count(&conn, "inbox_deferred", "consumer", "c-keep"),
        1
    );
    let events_after: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(events_after, events_before);

    // Remover apenas inexistente ou lista vazia não é erro e não sinaliza mudança.
    assert_eq!(
        bus.remove_consumers(&["c-inexistente".to_string()])
            .await
            .unwrap(),
        0
    );
    assert_eq!(*pending_rx.borrow(), v1);
    assert_eq!(bus.remove_consumers(&[]).await.unwrap(), 0);
    assert_eq!(*pending_rx.borrow(), v1);
}

#[tokio::test]
async fn resume_rolls_back_all_inboxes_and_rejects_replay_after_lost_reply() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("resume.db");
    let open =
        || SqliteBus::open_with_clock(&path, Arc::new(ManualClock::new(base_time()))).unwrap();
    let bus = open();
    let mut pending = std::collections::BTreeMap::new();
    for name in ["a", "b", "new"] {
        let subject = format!("msgs.{name}");
        bus.ensure_consumer(
            name,
            SubjectFilter::parse(&subject).unwrap(),
            Duration::from_secs(30),
            3,
        )
        .await
        .unwrap();
        if name != "new" {
            let seq = bus
                .publish(make_event(&subject, "message", 1))
                .await
                .unwrap()
                .seq;
            pending.insert(name.to_owned(), vec![seq]);
        }
    }
    assert_eq!(bus.fetch("a", 1, Duration::ZERO).await.unwrap().len(), 1);
    let batch = || {
        vec![
            make_event("msgs.new", "message", 1),
            make_event("msgs.new", "message", 2),
        ]
    };
    let mut stale = pending.clone();
    stale.get_mut("b").unwrap().clear();
    assert!(bus.commit_resume(batch(), stale).await.is_err());
    assert_eq!(bus.pending_inbox_events("a").await.unwrap().len(), 1);
    assert!(bus.pending_inbox_events("new").await.unwrap().is_empty());
    bus.commit_resume(batch(), pending.clone()).await.unwrap();
    drop(bus);
    let bus = open();
    assert!(bus.commit_resume(batch(), pending).await.is_err());
    for name in ["a", "b"] {
        assert!(bus.pending_inbox_events(name).await.unwrap().is_empty());
    }
    assert_eq!(bus.pending_inbox_events("new").await.unwrap().len(), 2);
}

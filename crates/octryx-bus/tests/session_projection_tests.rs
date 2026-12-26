use std::path::PathBuf;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use octryx_bus::{EventBus, SqliteBus};
use octryx_core::api::{
    AgentExitedPayload, AgentSpawnedPayload, AgentStateChangedPayload, SessionInfo,
};
use octryx_core::{
    Event, EventBuilder, EventId, Participant, SessionId, SessionRole, SessionState, StateChange,
    StateSource, Subject,
};
use rusqlite::Connection;
use tempfile::TempDir;

fn ts(offset_ms: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap() + ChronoDuration::milliseconds(offset_ms)
}

fn make_session_info(id: &str, started_ms: i64) -> SessionInfo {
    SessionInfo {
        function: None,
        permissions: vec![],
        session_id: SessionId::new(id).unwrap(),
        profile: "codex".to_string(),
        adapter: "codex".to_string(),
        role: SessionRole::Worker,
        state: SessionState::Starting,
        pid: Some(4242),
        workdir: PathBuf::from("/work"),
        task_id: None,
        native_session_id: None,
        started_at: ts(started_ms),
        ended_at: None,
        end_reason: None,
        warning: None,
        sandbox: Default::default(),
        attached_clients: 0,
    }
}

fn spawned_event(id: &str, started_ms: i64) -> Event {
    let payload = AgentSpawnedPayload {
        session: make_session_info(id, started_ms),
        program: "codex".to_string(),
        args: vec![],
        env_keys: vec!["PATH".to_string(), "SHELL".to_string()],
        harness_version: None,
        model: None,
        sandbox: Default::default(),
    };
    EventBuilder::new(Subject::agent(id, "spawned").unwrap(), "spawned")
        .payload(serde_json::to_value(payload).unwrap())
        .build_with_source(Participant::Core, EventId::new(), ts(started_ms))
}

fn state_event(
    id: &str,
    offset_ms: i64,
    from: SessionState,
    to: SessionState,
    source: StateSource,
) -> Event {
    let payload = AgentStateChangedPayload {
        from,
        change: StateChange {
            state: to,
            source,
            detail: "teste".to_string(),
        },
    };
    EventBuilder::new(
        Subject::agent(id, "state_changed").unwrap(),
        "state_changed",
    )
    .payload(serde_json::to_value(payload).unwrap())
    .build_with_source(Participant::Core, EventId::new(), ts(offset_ms))
}

fn exited_event(id: &str, offset_ms: i64, code: Option<i32>, reason: &str) -> Event {
    let payload = AgentExitedPayload {
        exit_code: code,
        reason: reason.to_string(),
    };
    EventBuilder::new(Subject::agent(id, "exited").unwrap(), "exited")
        .payload(serde_json::to_value(payload).unwrap())
        .build_with_source(Participant::Core, EventId::new(), ts(offset_ms))
}

#[tokio::test]
async fn session_projection_tracks_active_and_exited_and_rebuilds_identically() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("octryx.db");

    let (before_all, before_active) = {
        let bus = SqliteBus::open(&db_path).unwrap();
        bus.publish(spawned_event("s-done", 0)).await.unwrap();
        bus.publish(state_event(
            "s-done",
            100,
            SessionState::Starting,
            SessionState::Idle,
            StateSource::Osc,
        ))
        .await
        .unwrap();
        bus.publish(state_event(
            "s-done",
            300,
            SessionState::Idle,
            SessionState::Exited { code: Some(0) },
            StateSource::Process,
        ))
        .await
        .unwrap();
        bus.publish(exited_event("s-done", 300, Some(0), "exit"))
            .await
            .unwrap();

        bus.publish(spawned_event("s-live", 400)).await.unwrap();
        bus.publish(state_event(
            "s-live",
            500,
            SessionState::Starting,
            SessionState::Busy,
            StateSource::Hook,
        ))
        .await
        .unwrap();

        let all = bus.list_sessions(true).await.unwrap();
        let active = bus.list_sessions(false).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].session_id.as_str(), "s-live");
        assert_eq!(all[0].end_reason.as_deref(), Some("exit"));
        assert_eq!(all[0].pid, None);
        (all, active)
    };

    // Limpa a tabela sessions manualmente e reconstrói com rebuild=true
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("DELETE FROM sessions", []).unwrap();
    }

    let bus = SqliteBus::open(&db_path).unwrap();
    let replayed = bus.recover_session_projections(true).await.unwrap();
    assert_eq!(replayed, 6);
    assert_eq!(bus.list_sessions(true).await.unwrap(), before_all);
    assert_eq!(bus.list_sessions(false).await.unwrap(), before_active);
    assert_eq!(
        bus.get_session(&SessionId::new("s-done").unwrap())
            .await
            .unwrap(),
        Some(before_all[0].clone())
    );
}

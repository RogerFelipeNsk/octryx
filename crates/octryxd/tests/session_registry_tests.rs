use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use octryx_bus::{EventBus, ManualClock, SqliteBus};
use octryx_core::api::{
    AgentExitedPayload, AgentSpawnedPayload, AgentStateChangedPayload, METHOD_SESSION_GET,
    METHOD_SESSION_LIST, METHOD_SESSION_SPAWN, SessionInfo, SessionSpawnResult,
};
use octryx_core::{
    Event, EventBuilder, EventId, Participant, SessionId, SessionRole, SessionState, StateChange,
    StateSource, Subject,
};
use octryxd::{
    DaemonConfig, METHOD_SESSION_METRICS, SessionMetrics, start_daemon, start_daemon_with_bus,
};
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct RpcClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl RpcClient {
    async fn connect(sock: &Path) -> Self {
        let stream = UnixStream::connect(sock).await.unwrap();
        let (r, w) = stream.into_split();
        Self {
            reader: BufReader::new(r),
            writer: w,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();

        let mut resp_line = String::new();
        self.reader.read_line(&mut resp_line).await.unwrap();
        serde_json::from_str(&resp_line).unwrap()
    }
}

#[tokio::test]
async fn daemon_rebuild_projections_preserves_session_registry() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();

    let script = workdir.join("short.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import sys
sys.stdout.write("$ ")
sys.stdout.flush()
for raw in sys.stdin:
    if raw.strip() == "bye":
        sys.exit(0)
"#,
    );
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ),
    )
    .unwrap();

    let before: SessionInfo = {
        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

        let spawn = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "custom",
                    "role": "worker",
                    "workdir": workdir,
                    "session_id": "sess-reg-1",
                    "env": env,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        let _: SessionSpawnResult = serde_json::from_value(spawn["result"].clone()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        daemon.shutdown().await.unwrap();

        let daemon2 = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc2 = RpcClient::connect(daemon2.socket_path()).await;
        let got = rpc2
            .call(
                METHOD_SESSION_GET,
                serde_json::json!({ "session_id": "sess-reg-1" }),
            )
            .await;
        let info: SessionInfo = serde_json::from_value(got["result"].clone()).unwrap();
        assert!(info.state.is_exited());
        assert_eq!(info.end_reason.as_deref(), Some("daemon_shutdown"));
        daemon2.shutdown().await.unwrap();
        info
    };

    // Apaga projeção sessions manualmente e sobe com rebuild_projections=true
    {
        let conn = Connection::open(data_dir.path().join("octryx.db")).unwrap();
        conn.execute("DELETE FROM sessions", []).unwrap();
    }

    let daemon3 = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc3 = RpcClient::connect(daemon3.socket_path()).await;
    let rebuilt: SessionInfo = serde_json::from_value(
        rpc3.call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "sess-reg-1" }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(rebuilt, before);

    let list_active: Vec<SessionInfo> = serde_json::from_value(
        rpc3.call(
            METHOD_SESSION_LIST,
            serde_json::json!({ "include_exited": false }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(list_active.is_empty());

    let list_all: Vec<SessionInfo> = serde_json::from_value(
        rpc3.call(
            METHOD_SESSION_LIST,
            serde_json::json!({ "include_exited": true }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(list_all, vec![before]);
    daemon3.shutdown().await.unwrap();
}

#[tokio::test]
async fn daemon_restart_marks_previously_live_sessions_as_daemon_restart() {
    let data_dir = TempDir::new().unwrap();
    let db_path = data_dir.path().join("octryx.db");

    // Simula sessão que estava viva no banco antes de uma queda abrupta do daemon (sem exited).
    let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 13, 0, 0).unwrap();
    {
        let bus = SqliteBus::open(&db_path).unwrap();
        let spawned = AgentSpawnedPayload {
            session: SessionInfo {
                function: None,
                permissions: vec![],
                session_id: SessionId::new("sess-crashed").unwrap(),
                profile: "codex".to_string(),
                adapter: "codex".to_string(),
                role: SessionRole::Worker,
                state: SessionState::Starting,
                pid: Some(99999),
                workdir: data_dir.path().to_path_buf(),
                task_id: None,
                native_session_id: None,
                started_at: t0,
                ended_at: None,
                end_reason: None,
                warning: None,
                sandbox: Default::default(),
                attached_clients: 2,
            },
            program: "codex".to_string(),
            args: vec![],
            env_keys: vec!["PATH".to_string()],
            harness_version: None,
            model: None,
            sandbox: Default::default(),
        };
        let ev1 = EventBuilder::new(
            Subject::agent("sess-crashed", "spawned").unwrap(),
            "spawned",
        )
        .payload(serde_json::to_value(spawned).unwrap())
        .build_with_source(Participant::Core, EventId::new(), t0);
        bus.publish(ev1).await.unwrap();

        let state_ev = EventBuilder::new(
            Subject::agent("sess-crashed", "state_changed").unwrap(),
            "state_changed",
        )
        .payload(
            serde_json::to_value(AgentStateChangedPayload {
                from: SessionState::Starting,
                change: StateChange {
                    state: SessionState::Busy,
                    source: StateSource::Osc,
                    detail: "working".to_string(),
                },
            })
            .unwrap(),
        )
        .build_with_source(
            Participant::Core,
            EventId::new(),
            t0 + chrono::Duration::seconds(5),
        );
        bus.publish(state_ev).await.unwrap();
    }

    // Sobe o daemon normalmente: deve marcar sess-crashed como encerrada com end_reason = daemon_restart
    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let got: SessionInfo = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "sess-crashed" }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(got.state, SessionState::Exited { code: None });
    assert_eq!(got.end_reason.as_deref(), Some("daemon_restart"));
    assert!(got.ended_at.is_some());
    assert_eq!(got.pid, None);
    assert_eq!(got.attached_clients, 0);

    let active: Vec<SessionInfo> = serde_json::from_value(
        rpc.call(
            METHOD_SESSION_LIST,
            serde_json::json!({ "include_exited": false }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(active.is_empty());

    daemon.shutdown().await.unwrap();

    // Verifica que reconstrução (--rebuild-projections) mantém o mesmo daemon_restart
    let daemon2 = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: true,
    })
    .await
    .unwrap();
    let mut rpc2 = RpcClient::connect(daemon2.socket_path()).await;
    let rebuilt: SessionInfo = serde_json::from_value(
        rpc2.call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "sess-crashed" }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(rebuilt, got);
    daemon2.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_metrics_computes_durations_turns_and_sources_from_known_sequence() {
    let data_dir = TempDir::new().unwrap();
    let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap();
    let clock = Arc::new(ManualClock::new(t0));
    let bus: Arc<dyn EventBus> = Arc::new(
        SqliteBus::open_with_clock(data_dir.path().join("octryx.db"), clock.clone()).unwrap(),
    );

    let sid = "sess-metrics";
    let push_state = |offset_ms: i64, from: SessionState, to: SessionState, source: StateSource| {
        let ts = t0 + chrono::Duration::milliseconds(offset_ms);
        EventBuilder::new(
            Subject::agent(sid, "state_changed").unwrap(),
            "state_changed",
        )
        .payload(
            serde_json::to_value(AgentStateChangedPayload {
                from,
                change: StateChange {
                    state: to,
                    source,
                    detail: "seq".to_string(),
                },
            })
            .unwrap(),
        )
        .build_with_source(Participant::Core, EventId::new(), ts)
    };

    let spawned_ev: Event = {
        let payload = AgentSpawnedPayload {
            session: SessionInfo {
                function: None,
                permissions: vec![],
                session_id: SessionId::new(sid).unwrap(),
                profile: "claude".to_string(),
                adapter: "claude-code".to_string(),
                role: SessionRole::Lead,
                state: SessionState::Starting,
                pid: Some(1234),
                workdir: data_dir.path().to_path_buf(),
                task_id: None,
                native_session_id: None,
                started_at: t0,
                ended_at: None,
                end_reason: None,
                warning: None,
                sandbox: Default::default(),
                attached_clients: 0,
            },
            program: "claude".to_string(),
            args: vec![],
            env_keys: vec!["PATH".to_string()],
            harness_version: None,
            model: None,
            sandbox: Default::default(),
        };
        EventBuilder::new(Subject::agent(sid, "spawned").unwrap(), "spawned")
            .payload(serde_json::to_value(payload).unwrap())
            .build_with_source(Participant::Core, EventId::new(), t0)
    };

    // Sequência conhecida:
    // 0..100ms: Starting (100ms)
    // 100..600ms: Idle (500ms) [Osc]
    // 600..1800ms: Busy (1200ms) [Hook] -> turno 1
    // 1800..2100ms: NeedsAttention (300ms) [Screen]
    // 2100..2900ms: Busy (800ms) [Hook] -> turno 2
    // 2900..3300ms: Idle (400ms) [Hook]
    // 3300ms: Exited(0) [Process]
    let events = vec![
        spawned_ev,
        push_state(
            100,
            SessionState::Starting,
            SessionState::Idle,
            StateSource::Osc,
        ),
        push_state(
            600,
            SessionState::Idle,
            SessionState::Busy,
            StateSource::Hook,
        ),
        push_state(
            1800,
            SessionState::Busy,
            SessionState::NeedsAttention,
            StateSource::Screen,
        ),
        push_state(
            2100,
            SessionState::NeedsAttention,
            SessionState::Busy,
            StateSource::Hook,
        ),
        push_state(
            2900,
            SessionState::Busy,
            SessionState::Idle,
            StateSource::Hook,
        ),
        push_state(
            3300,
            SessionState::Idle,
            SessionState::Exited { code: Some(0) },
            StateSource::Process,
        ),
        EventBuilder::new(Subject::agent(sid, "exited").unwrap(), "exited")
            .payload(
                serde_json::to_value(AgentExitedPayload {
                    exit_code: Some(0),
                    reason: "exit".to_string(),
                })
                .unwrap(),
            )
            .build_with_source(
                Participant::Core,
                EventId::new(),
                t0 + chrono::Duration::milliseconds(3300),
            ),
    ];

    for ev in events {
        bus.publish(ev).await.unwrap();
    }

    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        clock,
    )
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let resp = rpc
        .call(
            METHOD_SESSION_METRICS,
            serde_json::json!({ "session_id": sid }),
        )
        .await;
    assert!(resp.get("error").is_none(), "{resp:?}");
    let metrics: SessionMetrics = serde_json::from_value(resp["result"].clone()).unwrap();

    assert_eq!(metrics.session_id.as_str(), sid);
    assert_eq!(metrics.turns, 2);
    assert_eq!(metrics.active_ms, 2000);
    assert_eq!(metrics.client, "claude-code");
    assert!(metrics.usage.is_none());
    let mut report = serde_json::json!({"session_id":sid,"usage":{"tokens":{"input":100,"cached":60,"output":5},"account":{"remaining_percent":30,"resets_at":t0.timestamp()+3600}}});
    for (saldo, alert) in [
        (30, Some(30)),
        (30, None),
        (20, Some(20)),
        (25, None),
        (10, Some(10)),
    ] {
        report["usage"]["account"]["remaining_percent"] = serde_json::json!(saldo);
        let response = rpc.call("session.usage", report.clone()).await;
        assert!(response.get("error").is_none(), "{response}");
        assert_eq!(response["result"]["alert"], serde_json::json!(alert));
    }
    report["usage"]["account"]["resets_at"] = serde_json::json!(t0.timestamp() + 7200);
    assert_eq!(
        rpc.call("session.usage", report.clone()).await["result"]["alert"],
        10
    );
    report["usage"]["tokens"]["input"] = serde_json::json!(99);
    assert!(
        rpc.call("session.usage", report)
            .await
            .get("error")
            .is_some()
    );
    let current = rpc
        .call(
            METHOD_SESSION_METRICS,
            serde_json::json!({"session_id":sid}),
        )
        .await;
    assert_eq!(current["result"]["usage"]["tokens"]["input"], 100);
    assert_eq!(metrics.total_state_changes, 6);
    assert_eq!(metrics.state_durations_ms.get("starting"), Some(&100));
    assert_eq!(metrics.state_durations_ms.get("idle"), Some(&900));
    assert_eq!(metrics.state_durations_ms.get("busy"), Some(&2000));
    assert_eq!(
        metrics.state_durations_ms.get("needs_attention"),
        Some(&300)
    );
    assert_eq!(metrics.changes_by_source.get("osc"), Some(&1));
    assert_eq!(metrics.changes_by_source.get("hook"), Some(&3));
    assert_eq!(metrics.changes_by_source.get("screen"), Some(&1));
    assert_eq!(metrics.changes_by_source.get("process"), Some(&1));

    daemon.shutdown().await.unwrap();
}

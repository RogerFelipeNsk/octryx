use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use octryx_bus::{
    BusError, Clock, Delivery, EventBus, ExpiredReport, ManualClock, Published, SequencedEvent,
    SqliteBus, StateUpdate, SystemClock, TransactionResult,
};
use octryx_core::{
    Event, EventBuilder, EventId, Limits, Participant, RunId, Subject, SubjectFilter, Task, TaskId,
    TaskState, TaskStatus,
};
use octryxd::error::{
    RPC_ERR_CAS_CONFLICT, RPC_ERR_INVALID_TRANSITION, RPC_ERR_NOT_FOUND, RPC_ERR_VALIDATION_FAILED,
};
use octryxd::{DaemonConfig, MAX_UNIX_SOCKET_PATH_BYTES, start_daemon, start_daemon_with_bus};
use rusqlite::Connection;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;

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
        goal: "Testar Control API".to_string(),
        context: None,
        acceptance: vec!["critério 1".to_string()],
        allowed_paths: vec!["crates/**".to_string()],
        checks: vec![],
        limits: Limits::default(),
    }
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

    async fn next_notification(&mut self) -> Value {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(5), self.reader.read_line(&mut line))
            .await
            .expect("timeout aguardando notificação JSON-RPC")
            .unwrap();
        assert!(n > 0, "conexão encerrada antes da notificação");
        serde_json::from_str(&line).unwrap()
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn control_api_methods_and_error_codes() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    // Verifica permissões 0700 no data_dir e 0600 no socket (critério 6).
    let dir_mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let sock_mode = fs::metadata(daemon.socket_path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600);

    let mut client = RpcClient::connect(daemon.socket_path()).await;

    // 1. system.ping
    let ping = client.call("system.ping", Value::Null).await;
    assert_eq!(ping["result"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(ping["result"]["data_dir"], dir.path().display().to_string());
    assert_eq!(ping["result"]["pid"], std::process::id());

    // 2. -32002 validação falhou (com lista de erros)
    let mut bad_task = sample_task("T-BAD");
    bad_task.goal = "   ".to_string();
    bad_task.acceptance.clear();
    let err_val = client
        .call("task.create", serde_json::json!({ "task": bad_task }))
        .await;
    assert_eq!(err_val["error"]["code"], RPC_ERR_VALIDATION_FAILED);
    assert!(err_val["error"]["data"]["errors"].as_array().unwrap().len() >= 2);

    // 3. -32003 não encontrado
    let err_nf = client
        .call("task.get", serde_json::json!({ "task_id": "NOPE-1" }))
        .await;
    assert_eq!(err_nf["error"]["code"], RPC_ERR_NOT_FOUND);

    // 4. task.create (seq 1 = request rejeitado de bad_task, seq 2 = request T-100, seq 3 = created T-100)
    let task = sample_task("T-100");
    let created = client
        .call("task.create", serde_json::json!({ "task": task }))
        .await;
    assert_eq!(created["result"]["task_id"], "T-100");
    assert_eq!(created["result"]["seq"], 3);

    // 5. -32004 conflito de CAS / id duplicado (seq 4 = request rejeitado)
    let dup = client
        .call("task.create", serde_json::json!({ "task": task }))
        .await;
    assert_eq!(dup["error"]["code"], RPC_ERR_CAS_CONFLICT);

    // 6. task.assign (seq 5 = request assign, seq 6 = assigned)
    let assigned = client
        .call(
            "task.assign",
            serde_json::json!({ "task_id": "T-100", "assignee": "codex-1" }),
        )
        .await;
    assert_eq!(assigned["result"]["revision"], 2);
    assert_eq!(assigned["result"]["seq"], 6);

    // 7. -32001 transição inválida (atribuir novamente já estando ASSIGNED)
    let bad_trans = client
        .call(
            "task.assign",
            serde_json::json!({ "task_id": "T-100", "assignee": "agy" }),
        )
        .await;
    assert_eq!(bad_trans["error"]["code"], RPC_ERR_INVALID_TRANSITION);

    // 8. task.get
    let got = client
        .call("task.get", serde_json::json!({ "task_id": "T-100" }))
        .await;
    let state: TaskState = serde_json::from_value(got["result"].clone()).unwrap();
    assert_eq!(state.status, TaskStatus::Assigned);
    assert_eq!(state.assignee, Some(Participant::agent("codex-1").unwrap()));
    assert_eq!(state.revision, 2);

    // 9. task.cancel (cria T-101 em CREATED e cancela como human)
    client
        .call(
            "task.create",
            serde_json::json!({ "task": sample_task("T-101") }),
        )
        .await;
    let cancelled = client
        .call(
            "task.cancel",
            serde_json::json!({ "task_id": "T-101", "reason": "não necessária" }),
        )
        .await;
    assert_eq!(cancelled["result"]["revision"], 2);

    // 10. events.list
    let listed = client
        .call(
            "events.list",
            serde_json::json!({ "filter": "tasks.T-101.>", "from_seq": 1, "limit": 10 }),
        )
        .await;
    let evs = listed["result"].as_array().unwrap();
    assert_eq!(evs.len(), 2);
    assert_eq!(evs[0]["type"], "created");
    assert_eq!(evs[1]["type"], "cancelled");
    assert_eq!(evs[1]["source"], "human");

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn events_subscribe_delivers_history_and_live_to_two_clients() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let mut writer = RpcClient::connect(daemon.socket_path()).await;
    writer
        .call(
            "task.create",
            serde_json::json!({ "task": sample_task("T-SUB") }),
        )
        .await;

    let mut sub1 = RpcClient::connect(daemon.socket_path()).await;
    let mut sub2 = RpcClient::connect(daemon.socket_path()).await;

    let ack1 = sub1
        .call(
            "events.subscribe",
            serde_json::json!({ "filter": "tasks.>", "from_seq": 1 }),
        )
        .await;
    let ack2 = sub2
        .call(
            "events.subscribe",
            serde_json::json!({ "filter": "tasks.>", "from_seq": 1 }),
        )
        .await;
    assert_eq!(ack1["result"]["subscribed"], true);
    assert_eq!(ack2["result"]["subscribed"], true);

    // Ambos recebem histórico (created)
    let h1 = sub1.next_notification().await;
    let h2 = sub2.next_notification().await;
    assert_eq!(h1["method"], "events.event");
    assert_eq!(h1["params"]["event"]["type"], "created");
    assert_eq!(h2["params"]["event"]["type"], "created");

    // Evento ao vivo (assigned)
    writer
        .call(
            "task.assign",
            serde_json::json!({ "task_id": "T-SUB", "assignee": "claude-1" }),
        )
        .await;

    let l1 = sub1.next_notification().await;
    let l2 = sub2.next_notification().await;
    assert_eq!(l1["params"]["event"]["type"], "assigned");
    assert_eq!(l2["params"]["event"]["type"], "assigned");

    drop(sub1);
    drop(sub2);
    drop(writer);
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn restart_and_projection_rebuild_preserve_identical_state() {
    let dir = TempDir::new().unwrap();

    // Ciclo 1: cria e atribui
    {
        let daemon = start_daemon(DaemonConfig {
            data_dir: dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut client = RpcClient::connect(daemon.socket_path()).await;
        client
            .call(
                "task.create",
                serde_json::json!({ "task": sample_task("T-REC") }),
            )
            .await;
        client
            .call(
                "task.assign",
                serde_json::json!({ "task_id": "T-REC", "assignee": "codex-1" }),
            )
            .await;
        daemon.shutdown().await.unwrap();
    }

    // Ciclo 2: reinicia e verifica estado + seq contínuo
    let state_before_wipe: TaskState = {
        let daemon = start_daemon(DaemonConfig {
            data_dir: dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut client = RpcClient::connect(daemon.socket_path()).await;
        let got = client
            .call("task.get", serde_json::json!({ "task_id": "T-REC" }))
            .await;
        let st: TaskState = serde_json::from_value(got["result"].clone()).unwrap();
        assert_eq!(st.status, TaskStatus::Assigned);
        assert_eq!(st.revision, 2);

        // Cria mais uma task para confirmar seq contínuo após restart (4 anteriores + request + created = seq 6)
        let next = client
            .call(
                "task.create",
                serde_json::json!({ "task": sample_task("T-REC2") }),
            )
            .await;
        assert_eq!(next["result"]["seq"], 6);

        daemon.shutdown().await.unwrap();
        st
    };

    // Apaga manualmente task_state e reinicia com --rebuild-projections
    {
        let conn = Connection::open(dir.path().join("octryx.db")).unwrap();
        conn.execute("DELETE FROM task_state", []).unwrap();
    }

    {
        let daemon = start_daemon(DaemonConfig {
            data_dir: dir.path().to_path_buf(),
            rebuild_projections: true,
        })
        .await
        .unwrap();
        let mut client = RpcClient::connect(daemon.socket_path()).await;
        let got = client
            .call("task.get", serde_json::json!({ "task_id": "T-REC" }))
            .await;
        let rebuilt: TaskState = serde_json::from_value(got["result"].clone()).unwrap();
        assert_eq!(rebuilt, state_before_wipe);

        let got2 = client
            .call("task.get", serde_json::json!({ "task_id": "T-REC2" }))
            .await;
        assert_eq!(got2["result"]["status"], "CREATED");
        daemon.shutdown().await.unwrap();
    }

    // Também garante reconstrução automática quando task_state foi apagada sem --rebuild-projections
    {
        let conn = Connection::open(dir.path().join("octryx.db")).unwrap();
        conn.execute("DELETE FROM task_state", []).unwrap();
    }
    let daemon = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut client = RpcClient::connect(daemon.socket_path()).await;
    let got = client
        .call("task.get", serde_json::json!({ "task_id": "T-REC" }))
        .await;
    let auto_rebuilt: TaskState = serde_json::from_value(got["result"].clone()).unwrap();
    assert_eq!(auto_rebuilt, state_before_wipe);
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn second_daemon_in_same_data_dir_is_refused() {
    let dir = TempDir::new().unwrap();
    let first = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let second = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await;
    let err = match second {
        Ok(_) => panic!("segundo daemon deveria ter sido recusado"),
        Err(err) => err,
    };
    let msg = err.to_string();
    assert!(
        msg.contains("já está rodando"),
        "mensagem inesperada: {msg}"
    );

    first.shutdown().await.unwrap();
}

#[tokio::test]
async fn binary_shuts_down_cleanly_on_sigterm_and_removes_socket() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("octryxd.sock");

    let child = Command::new(env!("CARGO_BIN_EXE_octryxd"))
        .arg("--data-dir")
        .arg(dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let mut guard = ChildGuard(Some(child));

    // Aguarda o socket ficar disponível
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if sock.exists() && UnixStream::connect(&sock).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sock.exists(), "socket não foi criado a tempo");

    let mut client = RpcClient::connect(&sock).await;
    let ping = client.call("system.ping", Value::Null).await;
    assert_eq!(ping["result"]["version"], env!("CARGO_PKG_VERSION"));
    drop(client);

    // Envia SIGTERM ao processo
    let status = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success());

    let child_ref = guard.0.as_mut().unwrap();
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let exit_status = loop {
        if let Some(st) = child_ref.try_wait().unwrap() {
            break st;
        }
        assert!(
            std::time::Instant::now() < wait_deadline,
            "octryxd não encerrou após SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    guard.0.take();

    assert!(exit_status.success(), "exit status: {exit_status}");
    assert!(
        !sock.exists(),
        "socket deveria ter sido removido no shutdown"
    );
}

#[tokio::test]
async fn scheduler_publishes_max_deliver_advisory_automatically_without_extra_fetch() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let bus = Arc::clone(daemon.bus());
    bus.ensure_consumer(
        "auto-expire",
        SubjectFilter::parse("tasks.>").unwrap(),
        Duration::from_millis(200),
        1,
    )
    .await
    .unwrap();

    let mut advisories = bus
        .subscribe(
            SubjectFilter::parse("advisories.consumer.max_deliveries").unwrap(),
            Some(1),
        )
        .await
        .unwrap();

    let ev = EventBuilder::new(Subject::parse("tasks.T-AUTO.created").unwrap(), "created")
        .build_with_source(Participant::Core, EventId::new(), Utc::now());
    let published = bus.publish(ev).await.unwrap();

    // Um único fetch sem ack (e nenhum fetch ou process_expired adicional).
    let got = bus.fetch("auto-expire", 1, Duration::ZERO).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].seq, published.seq);

    let start = Instant::now();
    let adv = tokio::time::timeout(Duration::from_secs(3), advisories.next())
        .await
        .expect("agendador não publicou advisory no prazo")
        .unwrap()
        .unwrap();
    assert!(
        start.elapsed() >= Duration::from_millis(150),
        "advisory chegou cedo demais: {:?}",
        start.elapsed()
    );
    assert_eq!(adv.event.payload["consumer"], "auto-expire");
    assert_eq!(adv.event.payload["seq"], published.seq);
    assert_eq!(adv.event.payload["attempts"], 1);

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn scheduler_wakes_early_when_shorter_deadline_arrives_while_sleeping() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let bus = Arc::clone(daemon.bus());
    bus.ensure_consumer(
        "slow-c",
        SubjectFilter::parse("topics.slow.>").unwrap(),
        Duration::from_secs(60),
        1,
    )
    .await
    .unwrap();
    bus.ensure_consumer(
        "fast-c",
        SubjectFilter::parse("topics.fast.>").unwrap(),
        Duration::from_millis(150),
        1,
    )
    .await
    .unwrap();

    let mut advisories = bus
        .subscribe(
            SubjectFilter::parse("advisories.consumer.max_deliveries").unwrap(),
            Some(1),
        )
        .await
        .unwrap();

    // Coloca slow-c pendente com prazo de 60s para o agendador dormir até ele.
    let ev_slow = EventBuilder::new(Subject::parse("topics.slow.ping").unwrap(), "ping")
        .build_with_source(Participant::Core, EventId::new(), Utc::now());
    bus.publish(ev_slow).await.unwrap();
    assert_eq!(
        bus.fetch("slow-c", 1, Duration::ZERO).await.unwrap().len(),
        1
    );

    tokio::time::sleep(Duration::from_millis(40)).await;

    // Agora surge pendência mais curta (150ms): agendador deve acordar e emitir advisory antes de 2s.
    let ev_fast = EventBuilder::new(Subject::parse("topics.fast.ping").unwrap(), "ping")
        .build_with_source(Participant::Core, EventId::new(), Utc::now());
    let fast_pub = bus.publish(ev_fast).await.unwrap();
    assert_eq!(
        bus.fetch("fast-c", 1, Duration::ZERO).await.unwrap().len(),
        1
    );

    let adv = tokio::time::timeout(Duration::from_secs(2), advisories.next())
        .await
        .expect("agendador não acordou para prazo mais curto")
        .unwrap()
        .unwrap();
    assert_eq!(adv.event.payload["consumer"], "fast-c");
    assert_eq!(adv.event.payload["seq"], fast_pub.seq);

    daemon.shutdown().await.unwrap();
}

struct FailingDeadlineBus {
    pending_tx: watch::Sender<u64>,
}

impl EventBus for FailingDeadlineBus {
    fn publish(&self, _event: Event) -> BoxFuture<'_, Result<Published, BusError>> {
        Box::pin(async { Err(BusError::BusClosed) })
    }
    fn subscribe(
        &self,
        _filter: SubjectFilter,
        _from_seq: Option<u64>,
    ) -> BoxFuture<'_, Result<BoxStream<'static, Result<SequencedEvent, BusError>>, BusError>> {
        Box::pin(async { Err(BusError::BusClosed) })
    }
    fn list(
        &self,
        _filter: &SubjectFilter,
        _from_seq: Option<u64>,
        _limit: usize,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn transaction(
        &self,
        _state_updates: Vec<StateUpdate>,
        _events: Vec<Event>,
    ) -> BoxFuture<'_, Result<TransactionResult, BusError>> {
        Box::pin(async { Err(BusError::BusClosed) })
    }
    fn get_task_state(&self, _id: &TaskId) -> BoxFuture<'_, Result<Option<TaskState>, BusError>> {
        Box::pin(async { Ok(None) })
    }
    fn ensure_consumer(
        &self,
        _name: &str,
        _filter: SubjectFilter,
        _ack_wait: Duration,
        _max_deliver: u32,
    ) -> BoxFuture<'_, Result<(), BusError>> {
        Box::pin(async { Ok(()) })
    }
    fn fetch(
        &self,
        _consumer: &str,
        _max: usize,
        _wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn ack(&self, _consumer: &str, _seq: u64) -> BoxFuture<'_, Result<(), BusError>> {
        Box::pin(async { Ok(()) })
    }
    fn nak(
        &self,
        _consumer: &str,
        _seq: u64,
        _delay: Duration,
    ) -> BoxFuture<'_, Result<(), BusError>> {
        Box::pin(async { Ok(()) })
    }
    fn next_pending_deadline(&self) -> BoxFuture<'_, Result<Option<DateTime<Utc>>, BusError>> {
        Box::pin(async { Err(BusError::InvalidEvent("falha simulada no banco".into())) })
    }
    fn process_expired(&self) -> BoxFuture<'_, Result<ExpiredReport, BusError>> {
        Box::pin(async { Ok(ExpiredReport::default()) })
    }
    fn recover_task_projections(&self, _rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>> {
        Box::pin(async { Ok(0) })
    }
    fn recover_session_projections(
        &self,
        _rebuild: bool,
    ) -> BoxFuture<'_, Result<usize, BusError>> {
        Box::pin(async { Ok(0) })
    }
    fn get_session(
        &self,
        _id: &octryx_core::SessionId,
    ) -> BoxFuture<'_, Result<Option<octryx_core::api::SessionInfo>, BusError>> {
        Box::pin(async { Ok(None) })
    }
    fn list_sessions(
        &self,
        _include_exited: bool,
    ) -> BoxFuture<'_, Result<Vec<octryx_core::api::SessionInfo>, BusError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn subscribe_pending_changes(&self) -> watch::Receiver<u64> {
        self.pending_tx.subscribe()
    }
    fn get_event_by_id(
        &self,
        _id: &EventId,
    ) -> BoxFuture<'_, Result<Option<SequencedEvent>, BusError>> {
        Box::pin(async { Ok(None) })
    }
    fn fetch_correlated(
        &self,
        _consumer: &str,
        _correlation_id: Option<EventId>,
        _max: usize,
        _wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn count_unread(&self, _consumer: &str) -> BoxFuture<'_, Result<u32, BusError>> {
        Box::pin(async { Ok(0) })
    }
    fn unread_event_ids(&self, _consumer: &str) -> BoxFuture<'_, Result<Vec<EventId>, BusError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

#[tokio::test]
async fn scheduler_fatal_error_terminates_daemon_instead_of_dying_silently() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("octryxd.sock");
    let (pending_tx, _) = watch::channel(0_u64);
    let bus: Arc<dyn EventBus> = Arc::new(FailingDeadlineBus { pending_tx });

    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        Arc::new(SystemClock),
    )
    .await
    .unwrap();

    let err = tokio::time::timeout(Duration::from_secs(3), daemon.wait())
        .await
        .expect("daemon deveria encerrar em erro fatal do agendador")
        .unwrap_err();
    assert!(
        err.to_string().contains("agendador"),
        "erro inesperado: {err}"
    );
    assert!(!sock.exists(), "socket deveria ser removido em erro fatal");
}

#[tokio::test]
async fn start_daemon_rejects_overlong_socket_path() {
    let long_dir = PathBuf::from(format!("/tmp/{}", "x".repeat(MAX_UNIX_SOCKET_PATH_BYTES)));
    let err = match start_daemon(DaemonConfig {
        data_dir: long_dir,
        rebuild_projections: false,
    })
    .await
    {
        Ok(_) => panic!("start_daemon deveria recusar data_dir longo demais"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("SUN_LEN"), "mensagem: {msg}");
    assert!(msg.contains("--data-dir"), "mensagem: {msg}");
}

#[tokio::test]
async fn d22_request_events_and_causation_id_for_accepted_and_rejected_commands() {
    let dir = TempDir::new().unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let mut client = RpcClient::connect(daemon.socket_path()).await;

    // 1. Pedido inválido (validação) -> registra requests.task.create rejeitado sem evento de transição
    let mut bad_task = sample_task("T-D22-BAD");
    bad_task.goal = String::new();
    let bad_resp = client
        .call("task.create", serde_json::json!({ "task": bad_task }))
        .await;
    assert_eq!(bad_resp["error"]["code"], RPC_ERR_VALIDATION_FAILED);

    // 2. Pedido válido de criação + atribuição + cancelamento
    assert!(
        client
            .call(
                "task.create",
                serde_json::json!({ "task": sample_task("T-D22") }),
            )
            .await["result"]["task_id"]
            == "T-D22"
    );

    // 3. Pedido duplicado (CAS) -> registra requests.task.create rejeitado
    let dup_resp = client
        .call(
            "task.create",
            serde_json::json!({ "task": sample_task("T-D22") }),
        )
        .await;
    assert_eq!(dup_resp["error"]["code"], RPC_ERR_CAS_CONFLICT);

    // 4. Atribuição válida e depois atribuição inválida (já ASSIGNED)
    assert_eq!(
        client
            .call(
                "task.assign",
                serde_json::json!({ "task_id": "T-D22", "assignee": "codex-1" }),
            )
            .await["result"]["revision"],
        2
    );
    let invalid_assign = client
        .call(
            "task.assign",
            serde_json::json!({ "task_id": "T-D22", "assignee": "agy" }),
        )
        .await;
    assert_eq!(invalid_assign["error"]["code"], RPC_ERR_INVALID_TRANSITION);

    // 5. Cancelamento válido a partir de ASSIGNED (D21 + D22) e cancelamento inválido em estado terminal
    assert_eq!(
        client
            .call(
                "task.cancel",
                serde_json::json!({ "task_id": "T-D22", "reason": "desistência" }),
            )
            .await["result"]["revision"],
        3
    );
    let invalid_cancel = client
        .call(
            "task.cancel",
            serde_json::json!({ "task_id": "T-D22", "reason": "repetido" }),
        )
        .await;
    assert_eq!(invalid_cancel["error"]["code"], RPC_ERR_INVALID_TRANSITION);

    // Confere log completo de eventos
    let all_val = client
        .call(
            "events.list",
            serde_json::json!({ "filter": ">", "from_seq": 1, "limit": 50 }),
        )
        .await["result"]
        .clone();
    let events: Vec<Event> = serde_json::from_value(all_val).unwrap();

    // Esperados:
    // 0: requests.task.create (rejected, validation)
    // 1: requests.task.create (requested) + 2: tasks.T-D22.created (causation_id -> 1)
    // 3: requests.task.create (rejected, cas_conflict)
    // 4: requests.task.assign (requested) + 5: tasks.T-D22.assigned (causation_id -> 4)
    // 6: requests.task.assign (rejected, invalid_transition)
    // 7: requests.task.cancel (requested) + 8: tasks.T-D22.cancelled (causation_id -> 7)
    // 9: requests.task.cancel (rejected, invalid_transition)
    assert_eq!(events.len(), 10, "eventos obtidos: {events:#?}");

    assert_eq!(events[0].subject.as_str(), "requests.task.create");
    assert_eq!(events[0].event_type, "rejected");
    assert_eq!(events[0].source, Participant::Human);
    assert_eq!(events[0].payload["accepted"], false);
    assert_eq!(events[0].payload["error_kind"], "validation");
    assert!(!events[0].payload["reason"].as_str().unwrap().is_empty());

    assert_eq!(events[1].subject.as_str(), "requests.task.create");
    assert_eq!(events[1].event_type, "requested");
    assert_eq!(events[1].source, Participant::Human);
    assert_eq!(events[2].subject.as_str(), "tasks.T-D22.created");
    assert_eq!(events[2].source, Participant::Core);
    assert_eq!(events[2].causation_id, Some(events[1].id));

    assert_eq!(events[3].subject.as_str(), "requests.task.create");
    assert_eq!(events[3].event_type, "rejected");
    assert_eq!(events[3].payload["error_kind"], "cas_conflict");

    assert_eq!(events[4].subject.as_str(), "requests.task.assign");
    assert_eq!(events[4].event_type, "requested");
    assert_eq!(events[4].source, Participant::Human);
    assert_eq!(events[5].subject.as_str(), "tasks.T-D22.assigned");
    assert_eq!(events[5].source, Participant::Core);
    assert_eq!(events[5].causation_id, Some(events[4].id));

    assert_eq!(events[6].subject.as_str(), "requests.task.assign");
    assert_eq!(events[6].event_type, "rejected");
    assert_eq!(events[6].payload["error_kind"], "invalid_transition");

    assert_eq!(events[7].subject.as_str(), "requests.task.cancel");
    assert_eq!(events[7].event_type, "requested");
    assert_eq!(events[7].source, Participant::Human);
    assert_eq!(events[8].subject.as_str(), "tasks.T-D22.cancelled");
    assert_eq!(events[8].source, Participant::Human);
    assert_eq!(events[8].causation_id, Some(events[7].id));

    assert_eq!(events[9].subject.as_str(), "requests.task.cancel");
    assert_eq!(events[9].event_type, "rejected");
    assert_eq!(events[9].payload["error_kind"], "invalid_transition");

    daemon.shutdown().await.unwrap();
}

struct CountingBus {
    inner: SqliteBus,
    next_deadline_calls: AtomicUsize,
    process_expired_calls: AtomicUsize,
}

impl CountingBus {
    fn new(inner: SqliteBus) -> Self {
        Self {
            inner,
            next_deadline_calls: AtomicUsize::new(0),
            process_expired_calls: AtomicUsize::new(0),
        }
    }
}

impl EventBus for CountingBus {
    fn publish(&self, event: Event) -> BoxFuture<'_, Result<Published, BusError>> {
        self.inner.publish(event)
    }
    fn subscribe(
        &self,
        filter: SubjectFilter,
        from_seq: Option<u64>,
    ) -> BoxFuture<'_, Result<BoxStream<'static, Result<SequencedEvent, BusError>>, BusError>> {
        self.inner.subscribe(filter, from_seq)
    }
    fn list(
        &self,
        filter: &SubjectFilter,
        from_seq: Option<u64>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>> {
        self.inner.list(filter, from_seq, limit)
    }
    fn transaction(
        &self,
        state_updates: Vec<StateUpdate>,
        events: Vec<Event>,
    ) -> BoxFuture<'_, Result<TransactionResult, BusError>> {
        self.inner.transaction(state_updates, events)
    }
    fn get_task_state(&self, id: &TaskId) -> BoxFuture<'_, Result<Option<TaskState>, BusError>> {
        self.inner.get_task_state(id)
    }
    fn ensure_consumer(
        &self,
        name: &str,
        filter: SubjectFilter,
        ack_wait: Duration,
        max_deliver: u32,
    ) -> BoxFuture<'_, Result<(), BusError>> {
        self.inner
            .ensure_consumer(name, filter, ack_wait, max_deliver)
    }
    fn fetch(
        &self,
        consumer: &str,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        self.inner.fetch(consumer, max, wait)
    }
    fn ack(&self, consumer: &str, seq: u64) -> BoxFuture<'_, Result<(), BusError>> {
        self.inner.ack(consumer, seq)
    }
    fn nak(
        &self,
        consumer: &str,
        seq: u64,
        delay: Duration,
    ) -> BoxFuture<'_, Result<(), BusError>> {
        self.inner.nak(consumer, seq, delay)
    }
    fn next_pending_deadline(&self) -> BoxFuture<'_, Result<Option<DateTime<Utc>>, BusError>> {
        self.next_deadline_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.next_pending_deadline()
    }
    fn process_expired(&self) -> BoxFuture<'_, Result<ExpiredReport, BusError>> {
        self.process_expired_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.process_expired()
    }
    fn recover_task_projections(&self, rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>> {
        self.inner.recover_task_projections(rebuild)
    }
    fn recover_session_projections(&self, rebuild: bool) -> BoxFuture<'_, Result<usize, BusError>> {
        self.inner.recover_session_projections(rebuild)
    }
    fn get_session(
        &self,
        id: &octryx_core::SessionId,
    ) -> BoxFuture<'_, Result<Option<octryx_core::api::SessionInfo>, BusError>> {
        self.inner.get_session(id)
    }
    fn list_sessions(
        &self,
        include_exited: bool,
    ) -> BoxFuture<'_, Result<Vec<octryx_core::api::SessionInfo>, BusError>> {
        self.inner.list_sessions(include_exited)
    }
    fn subscribe_pending_changes(&self) -> watch::Receiver<u64> {
        self.inner.subscribe_pending_changes()
    }
    fn get_event_by_id(
        &self,
        id: &EventId,
    ) -> BoxFuture<'_, Result<Option<SequencedEvent>, BusError>> {
        self.inner.get_event_by_id(id)
    }
    fn fetch_correlated(
        &self,
        consumer: &str,
        correlation_id: Option<EventId>,
        max: usize,
        wait: Duration,
    ) -> BoxFuture<'_, Result<Vec<Delivery>, BusError>> {
        self.inner
            .fetch_correlated(consumer, correlation_id, max, wait)
    }
    fn count_unread(&self, consumer: &str) -> BoxFuture<'_, Result<u32, BusError>> {
        self.inner.count_unread(consumer)
    }
    fn unread_event_ids(&self, consumer: &str) -> BoxFuture<'_, Result<Vec<EventId>, BusError>> {
        self.inner.unread_event_ids(consumer)
    }
    fn pending_inbox_events(
        &self,
        consumer: &str,
    ) -> BoxFuture<'_, Result<Vec<SequencedEvent>, BusError>> {
        self.inner.pending_inbox_events(consumer)
    }
    fn dismiss_inbox_event(&self, consumer: &str, seq: u64) -> BoxFuture<'_, Result<(), BusError>> {
        self.inner.dismiss_inbox_event(consumer, seq)
    }
    fn remove_consumers(&self, names: &[String]) -> BoxFuture<'_, Result<usize, BusError>> {
        self.inner.remove_consumers(names)
    }
}

#[tokio::test]
async fn scheduler_does_not_spin_on_expired_delivery_without_consumer() {
    let dir = TempDir::new().unwrap();
    let clock = Arc::new(ManualClock::new(Utc::now()));
    let inner = SqliteBus::open_with_clock(dir.path().join("octryx.db"), clock.clone()).unwrap();

    inner
        .ensure_consumer(
            "idle-consumer",
            SubjectFilter::parse("msgs.idle").unwrap(),
            Duration::from_millis(50),
            100,
        )
        .await
        .unwrap();
    let ev = EventBuilder::new(Subject::parse("msgs.idle").unwrap(), "msg").build_with_source(
        Participant::Core,
        EventId::new(),
        clock.now(),
    );
    inner.publish(ev).await.unwrap();
    let got = inner
        .fetch("idle-consumer", 1, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(got.len(), 1);

    // Avança o relógio além do ack_wait para que a entrega já esteja vencida sem consumidor.
    clock.advance_ms(100);

    let counting = Arc::new(CountingBus::new(inner));
    let bus: Arc<dyn EventBus> = counting.clone();
    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        clock,
    )
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_secs(1)).await;
    let next_1 = counting.next_deadline_calls.load(Ordering::SeqCst);
    let proc_1 = counting.process_expired_calls.load(Ordering::SeqCst);

    tokio::time::sleep(Duration::from_secs(1)).await;
    let next_2 = counting.next_deadline_calls.load(Ordering::SeqCst);
    let proc_2 = counting.process_expired_calls.load(Ordering::SeqCst);

    daemon.shutdown().await.unwrap();

    assert!(
        next_1 <= 10,
        "next_pending_deadline chamado demais em 1s: {next_1}"
    );
    assert!(
        proc_1 <= 5,
        "process_expired chamado demais em 1s: {proc_1}"
    );
    assert_eq!(
        next_2, next_1,
        "next_pending_deadline cresceu na segunda janela de 1s: {next_1} -> {next_2}"
    );
    assert_eq!(
        proc_2, proc_1,
        "process_expired cresceu na segunda janela de 1s: {proc_1} -> {proc_2}"
    );
}

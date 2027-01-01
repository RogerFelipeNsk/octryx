use super::*;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

async fn reply(server: &UnixListener, method: &str, result: Value) -> UnixStream {
    let (mut socket, _) = server.accept().await.unwrap();
    answer(&mut socket, method, result).await;
    socket
}
async fn answer(socket: &mut UnixStream, method: &str, result: Value) {
    let mut line = String::new();
    BufReader::new(&mut *socket)
        .read_line(&mut line)
        .await
        .unwrap();
    let request: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(request["method"], method);
    let response = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
    socket
        .write_all(format!("{response}\n").as_bytes())
        .await
        .unwrap();
}

#[tokio::test]
async fn missing_and_incompatible_daemons_are_distinct() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    assert_eq!(snapshot(dir.path()).await, Err(Failure::Offline));
    let server = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
    let (result, _) = tokio::join!(
        snapshot(dir.path()),
        reply(&server, "run.list", json!({"unexpected":true}))
    );
    assert_eq!(result, Err(Failure::Protocol));
}

#[tokio::test]
async fn subscribe_before_snapshot_and_reconcile_duplicate_events() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let server = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
    let received = Notify::new();
    let daemon = async {
        let mut stream = reply(&server, "events.subscribe", json!({"subscribed":true})).await;
        let note = json!({"jsonrpc":"2.0","method":"events.event","params":{"event":{
            "id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","subject":"runs.run-1.paused","type":"paused",
            "source":"core","ts":"2026-12-30T01:00:00Z","payload":{"private":"hidden"}
        }}});
        stream
            .write_all(format!("{note}\n{note}\n").as_bytes())
            .await
            .unwrap();
        for state in ["ACTIVE", "PAUSED"] {
            let mut socket = reply(
                &server,
                "run.list",
                json!([{"run_id":"run-1","status":state,
                "workdir":"/demo","lead_session_id":"hidden","sessions":["hidden"]}]),
            )
            .await;
            if state == "ACTIVE" {
                answer(
                    &mut socket,
                    "run.inspect",
                    json!({"run_id":"run-1","status":"ACTIVE","sessions":[],"tasks":[]}),
                )
                .await;
            }
            answer(&mut socket, "approval.list", json!({"pending":[]})).await;
            received.notified().await;
        }
    };
    let rows = std::cell::RefCell::new(Vec::new());
    let watcher = observe(dir.path(), |batch| {
        assert_eq!(batch.runs.len(), 1);
        assert!(!serde_json::to_string(&batch).unwrap().contains("hidden"));
        received.notify_one();
        rows.borrow_mut().push(batch.runs[0].status);
        true
    });
    let (result, ()) = timeout(LIMIT, async { tokio::join!(watcher, daemon) })
        .await
        .unwrap();
    assert_eq!(result, Err(Failure::Offline));
    assert_eq!(rows.into_inner(), [RunStatus::Active, RunStatus::Paused]);
}

#[test]
fn bridge_rejects_arbitrary_commands() {
    use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
    let app = application(mock_builder())
        .build(mock_context(noop_assets()))
        .unwrap();
    let view = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .unwrap();
    for cmd in ["rpc", "run.end", "shell"] {
        let result = get_ipc_response(
            &view,
            tauri::webview::InvokeRequest {
                cmd: cmd.into(),
                callback: tauri::ipc::CallbackFn(0),
                error: tauri::ipc::CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: tauri::ipc::InvokeBody::default(),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        );
        assert!(result.is_err(), "comando inesperado aceito: {cmd}");
    }
}

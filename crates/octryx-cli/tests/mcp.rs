//! TASK-B1: servidor MCP `octryx mcp` contra daemon falso e Claude Code real.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use octryx_core::SessionRole;
use octryx_core::api::{
    ERR_FORBIDDEN, ERR_GUARDRAIL, METHOD_AGENT_GITHUB, METHOD_AGENT_HANDOFF_DONE,
    METHOD_AGENT_PLAYBOOK, METHOD_AGENT_REVIEW, METHOD_AGENT_SPAWN, METHOD_AGENT_STATUS,
    METHOD_AGENT_TASK_CREATE, METHOD_AGENT_WHOAMI, METHOD_EVENTS_WAIT, METHOD_INBOX_ACK,
    METHOD_INBOX_READ, METHOD_MSG_REPLY, METHOD_MSG_SEND, METHOD_RUN_END, METHOD_RUN_LIST,
    METHOD_RUN_PAUSE, METHOD_TASK_SIGNAL, tools, tools_for_role,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as TokioBufReader};
use tokio::net::UnixListener;
use tokio::sync::watch;

const MSG_ID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

struct FakeDaemon {
    dir: TempDir,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    handle: Option<JoinHandle<()>>,
    stop: Option<watch::Sender<bool>>,
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        let sock = self.dir.path().join("octryxd.sock");
        let _ = std::os::unix::net::UnixStream::connect(&sock);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl FakeDaemon {
    fn start() -> Self {
        let dir = TempDir::new().unwrap();
        let sock = dir.path().join("octryxd.sock");
        let calls = Arc::new(Mutex::new(Vec::new()));
        let calls_bg = Arc::clone(&calls);
        let (stop, stop_rx) = watch::channel(false);
        let handle = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::bind(&sock).unwrap();
                loop {
                    let mut stop_rx = stop_rx.clone();
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break };
                            if *stop_rx.borrow() {
                                break;
                            }
                            let calls_bg = Arc::clone(&calls_bg);
                            tokio::spawn(async move {
                                handle_conn(stream, calls_bg).await;
                            });
                        }
                    }
                }
            });
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let sock_path = dir.path().join("octryxd.sock");
        while !sock_path.exists() {
            assert!(Instant::now() < deadline, "socket falso ausente");
            thread::sleep(Duration::from_millis(5));
        }
        Self {
            dir,
            calls,
            handle: Some(handle),
            stop: Some(stop),
        }
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }
}

async fn handle_conn(stream: tokio::net::UnixStream, calls: Arc<Mutex<Vec<(String, Value)>>>) {
    let (reader, mut writer) = stream.into_split();
    let mut reader = TokioBufReader::new(reader);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => return,
        };
        let method = req["method"].as_str().unwrap_or("").to_string();
        let params = req.get("params").cloned().unwrap_or(Value::Null);
        calls.lock().unwrap().push((method.clone(), params.clone()));
        let (ok, payload) = dispatch_daemon(&method, &params);
        let resp = if ok {
            json!({"jsonrpc": "2.0", "id": req["id"], "result": payload})
        } else {
            json!({"jsonrpc": "2.0", "id": req["id"], "error": payload})
        };
        let mut out = serde_json::to_string(&resp).unwrap();
        out.push('\n');
        if writer.write_all(out.as_bytes()).await.is_err() {
            return;
        }
        let _ = writer.flush().await;
    }
}

fn dispatch_daemon(method: &str, params: &Value) -> (bool, Value) {
    let token = params.get("token").and_then(Value::as_str).unwrap_or("");
    match method {
        METHOD_AGENT_WHOAMI => match role_for_token(token) {
            Some(role) => {
                let tools = tools_for_role(role)
                    .iter()
                    .map(|s| Value::String((*s).to_string()))
                    .collect::<Vec<_>>();
                (
                    true,
                    json!({
                        "session_id": if role == SessionRole::Lead { "sess-lead" } else { "sess-worker" },
                        "role": match role {
                            SessionRole::Lead => "lead",
                            SessionRole::Worker => "worker",
                            SessionRole::Reviewer => "reviewer",
                        },
                        "lead_session_id": (role == SessionRole::Worker).then_some("sess-lead"),
                        "tools": tools,
                    }),
                )
            }
            None => (false, json!({"code": -32012, "message": "token inválido"})),
        },
        METHOD_MSG_SEND => {
            if params.get("to").and_then(Value::as_str) == Some("loop-peer") {
                return (
                    false,
                    json!({"code": ERR_GUARDRAIL, "message": "profundidade causal excedida"}),
                );
            }
            (true, json!({"message_id": MSG_ID, "seq": 1, "unread": 2}))
        }
        METHOD_MSG_REPLY | METHOD_INBOX_ACK => (true, json!({"unread": 0})),
        METHOD_INBOX_READ | METHOD_EVENTS_WAIT => (
            true,
            json!({"items": [], "unread": 1, "timed_out": method == METHOD_EVENTS_WAIT}),
        ),
        METHOD_AGENT_GITHUB if role_for_token(token) != Some(SessionRole::Lead) => (
            false,
            json!({"code": ERR_FORBIDDEN, "message": "GitHub exige lead"}),
        ),
        METHOD_AGENT_GITHUB => (true, json!({"action":params["action"]})),
        METHOD_AGENT_REVIEW => (true, json!({"untrusted_review_json":"abc","next_offset":6})),
        METHOD_AGENT_TASK_CREATE => {
            if role_for_token(token) != Some(SessionRole::Lead) {
                return (
                    false,
                    json!({"code": ERR_FORBIDDEN, "message": "papel worker não pode create_task"}),
                );
            }
            (true, json!({"unread": 0}))
        }
        METHOD_AGENT_SPAWN => {
            if role_for_token(token) != Some(SessionRole::Lead) {
                return (
                    false,
                    json!({"code": ERR_FORBIDDEN, "message": "papel worker não pode spawn_agent"}),
                );
            }
            (
                true,
                json!({
                    "session_id": "sess-w1",
                    "worktree": "/tmp/octryx-worktrees/sess-w1",
                    "branch": "octryx/sess-w1",
                    "unread": 0
                }),
            )
        }
        METHOD_AGENT_STATUS => (
            true,
            json!({"sessions": [], "run_id": "run-example", "unread": 0}),
        ),
        METHOD_AGENT_PLAYBOOK => (
            true,
            json!({
                "content": "# Playbook\n",
                "source": "project",
                "profiles": [{ "name": "claude", "adapter": "claude-code", "model": null, "effort": null }]
            }),
        ),
        METHOD_TASK_SIGNAL => (
            true,
            json!({
                "task_id": "TASK-B2",
                "status": "SUBMITTED",
                "round": 1,
                "unread": 0
            }),
        ),
        METHOD_RUN_LIST => (
            true,
            json!([{
                "run_id": "run-sess-orig",
                "status": "ACTIVE",
                "lead_session_id": "sess-lead",
                "workdir": "/tmp/work",
                "sessions": ["sess-lead"],
                "manifest": null
            }]),
        ),
        METHOD_RUN_PAUSE | METHOD_RUN_END | METHOD_AGENT_HANDOFF_DONE => (true, json!({})),
        _ => (true, json!({})),
    }
}

fn role_for_token(token: &str) -> Option<SessionRole> {
    match token {
        "tok-lead" => Some(SessionRole::Lead),
        "tok-worker" => Some(SessionRole::Worker),
        _ => None,
    }
}

struct McpProc {
    child: Child,
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Drop for McpProc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl McpProc {
    fn start(data_dir: &Path, token: Option<&str>) -> Self {
        Self::start_in(data_dir, token, None)
    }

    fn start_in(data_dir: &Path, token: Option<&str>, cwd: Option<&Path>) -> Self {
        let mut cmd = Command::new(octryx_bin());
        cmd.arg("--data-dir")
            .arg(data_dir)
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("OCTRYX_DATA_DIR", data_dir);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        match token {
            Some(tok) => {
                cmd.env("OCTRYX_SESSION_TOKEN", tok);
            }
            None => {
                cmd.env_remove("OCTRYX_SESSION_TOKEN");
            }
        }
        let mut child = cmd.spawn().expect("octryx mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.stdin, "{}", req).expect("write mcp");
        self.stdin.flush().expect("flush mcp");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read mcp");
        serde_json::from_str(&line).unwrap_or_else(|err| {
            panic!("resposta MCP inválida ({err}): {line}");
        })
    }

    fn notify(&mut self, method: &str) {
        let req = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": {}
        });
        writeln!(self.stdin, "{}", req).expect("write notify");
        self.stdin.flush().expect("flush notify");
    }

    fn handshake(&mut self) -> Value {
        let init = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "octryx-test", "version": "0" }
            }),
        );
        self.notify("notifications/initialized");
        let ping = self.request("ping", json!({}));
        assert_eq!(ping["result"], json!({}));
        init
    }
}

fn tool_names(list: &Value) -> Vec<String> {
    list["result"]["tools"]
        .as_array()
        .unwrap_or(&Vec::new())
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_string))
        .collect()
}

fn tool_text(resp: &Value) -> Value {
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    serde_json::from_str(text).unwrap_or_else(|_| json!({"raw": text}))
}

#[test]
fn github_routes_lead_without_overrides_or_credentials() {
    let daemon = FakeDaemon::start();
    let mut lead = McpProc::start(daemon.data_dir(), Some("tok-lead"));
    lead.handshake();
    let list = lead.request("tools/list", json!({}));
    let schema = &list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == tools::GITHUB)
        .unwrap()["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
    for args in [
        json!({"action":"watch","number":27}),
        json!({"action":"create_pr","title":"Test","body":"Body"}),
        json!({"action":"release","title":"Test","body":"Body","tag":"v1.2.3","target":"a".repeat(40)}),
    ] {
        let result = lead.request("tools/call", json!({"name":tools::GITHUB,"arguments":args}));
        assert_eq!(tool_text(&result)["action"], args["action"]);
        let mut expected = args;
        expected["token"] = json!("tok-lead");
        assert!(
            daemon
                .calls
                .lock()
                .unwrap()
                .contains(&(METHOD_AGENT_GITHUB.into(), expected))
        );
    }
    let before = daemon.calls.lock().unwrap().len();
    for args in [
        json!({"action":"enable"}),
        json!({"action":"prs","repo":"other/project"}),
        json!({"action":"issues","token":"tok-worker"}),
        json!({"action":"push","approved":true}),
    ] {
        let result = lead.request("tools/call", json!({"name":tools::GITHUB,"arguments":args}));
        assert_eq!(result["result"]["isError"], true);
    }
    assert_eq!(daemon.calls.lock().unwrap().len(), before);
}

#[test]
fn handshake_list_call_and_errors_by_role() {
    let daemon = FakeDaemon::start();

    let mut lead = McpProc::start(daemon.data_dir(), Some("tok-lead"));
    let init = lead.handshake();
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["capabilities"]["tools"], json!({}));
    assert_eq!(init["result"]["serverInfo"]["name"], "octryx");

    let listed = lead.request("tools/list", json!({}));
    let lead_tools = tool_names(&listed);
    assert!(lead_tools.contains(&tools::GET_PLAYBOOK.to_string()));
    assert!(lead_tools.contains(&tools::SPAWN_AGENT.to_string()));
    assert!(lead_tools.contains(&tools::CREATE_TASK.to_string()));
    assert!(lead_tools.contains(&tools::UPDATE_TASK_BASE.to_string()));
    assert!(lead_tools.contains(&tools::ASK.to_string()));
    for name in tools_for_role(SessionRole::Lead) {
        assert!(
            lead_tools.contains(&(*name).to_string()),
            "lead sem {name}: {lead_tools:?}"
        );
    }

    let send = lead.request(
        "tools/call",
        json!({
            "name": tools::SEND,
            "arguments": { "to": "sess-worker", "body": "oi" }
        }),
    );
    assert_ne!(send["result"]["isError"], true);
    let send_body = tool_text(&send);
    assert_eq!(send_body["message_id"], MSG_ID);
    assert_eq!(send_body["unread"], 2);

    let spawn = lead.request(
        "tools/call",
        json!({
            "name": tools::SPAWN_AGENT,
            "arguments": { "profile": "agy", "prompt": "pergunte ao lead" }
        }),
    );
    assert_ne!(spawn["result"]["isError"], true);
    let spawn_body = tool_text(&spawn);
    assert_eq!(spawn_body["session_id"], "sess-w1");
    assert_eq!(spawn_body["unread"], 0);

    let status = lead.request(
        "tools/call",
        json!({ "name": tools::STATUS, "arguments": {} }),
    );
    assert_ne!(status["result"]["isError"], true, "{status}");
    assert_eq!(tool_text(&status)["run_id"], "run-example");
    let wave = lead.request(
        "tools/call",
        json!({
            "name":tools::STATUS,"arguments":{"summary":true,"offset":4}
        }),
    );
    assert_ne!(wave["result"]["isError"], true);
    assert!(daemon.calls.lock().unwrap().contains(&(
        METHOD_AGENT_STATUS.into(),
        json!({"token":"tok-lead","summary":true,"offset":4})
    )));

    let review = lead.request(
        "tools/call",
        json!({
            "name": tools::READ_REVIEW,
            "arguments":{"task_id":"T-42","round":2,"commit":"abc","offset":3,"limit":3}
        }),
    );
    assert_eq!(tool_text(&review)["next_offset"], 6);
    assert!(daemon.calls.lock().unwrap().contains(&(
        METHOD_AGENT_REVIEW.into(),
        json!({"token":"tok-lead","task_id":"T-42","round":2,"commit":"abc","offset":3,"limit":3})
    )));
    let playbook = lead.request(
        "tools/call",
        json!({ "name": tools::GET_PLAYBOOK, "arguments": {} }),
    );
    assert_ne!(playbook["result"]["isError"], true, "{playbook}");
    let pb_body = tool_text(&playbook);
    assert_eq!(pb_body["source"], "project");
    assert_eq!(pb_body["content"], "# Playbook\n");
    assert_eq!(pb_body["profiles"][0]["name"], "claude");

    let methods: Vec<String> = daemon
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(m, _)| m.clone())
        .collect();
    assert!(
        methods.contains(&METHOD_AGENT_WHOAMI.to_string()),
        "whoami não foi chamado: {methods:?}"
    );
    assert!(
        methods.contains(&METHOD_MSG_SEND.to_string()),
        "msg.send não foi chamado: {methods:?}"
    );
    drop(lead);

    let mut worker = McpProc::start(daemon.data_dir(), Some("tok-worker"));
    worker.handshake();
    let worker_tools = tool_names(&worker.request("tools/list", json!({})));
    assert!(!worker_tools.contains(&tools::GET_PLAYBOOK.to_string()));
    assert!(!worker_tools.contains(&tools::SPAWN_AGENT.to_string()));
    assert!(!worker_tools.contains(&tools::READ_REVIEW.to_string()));
    assert!(!worker_tools.contains(&tools::GITHUB.to_string()));
    let forbidden_github = worker.request(
        "tools/call",
        json!({"name":tools::GITHUB,"arguments":{"action":"prs"}}),
    );
    assert_eq!(tool_text(&forbidden_github)["code"], ERR_FORBIDDEN);
    assert!(!worker_tools.contains(&tools::CREATE_TASK.to_string()));
    assert!(!worker_tools.contains(&tools::UPDATE_TASK_BASE.to_string()));
    assert!(worker_tools.contains(&tools::ASK.to_string()));
    assert!(worker_tools.contains(&tools::STATUS.to_string()));
    assert!(worker_tools.contains(&tools::SUBMIT.to_string()));
    assert!(worker_tools.contains(&tools::REPORT_PROGRESS.to_string()));
    for name in tools_for_role(SessionRole::Worker) {
        assert!(
            worker_tools.contains(&(*name).to_string()),
            "worker sem {name}: {worker_tools:?}"
        );
    }

    let forbidden = worker.request(
        "tools/call",
        json!({
            "name": tools::SPAWN_AGENT,
            "arguments": { "profile": "agy" }
        }),
    );
    assert_eq!(forbidden["result"]["isError"], true);
    let forbidden_body = tool_text(&forbidden);
    assert_eq!(forbidden_body["error"], "ERR_FORBIDDEN");
    assert_eq!(forbidden_body["code"], ERR_FORBIDDEN);

    let guard = worker.request(
        "tools/call",
        json!({
            "name": tools::ASK,
            "arguments": { "to": "loop-peer", "question": "ping" }
        }),
    );
    assert_eq!(guard["result"]["isError"], true);
    let guard_body = tool_text(&guard);
    assert_eq!(guard_body["error"], "ERR_GUARDRAIL");
    assert_eq!(guard_body["code"], ERR_GUARDRAIL);
}

#[test]
fn daemon_down_still_handshakes_and_explains_on_call() {
    let dir = TempDir::new().unwrap();
    let mut mcp = McpProc::start(dir.path(), Some("tok-lead"));
    let init = mcp.handshake();
    assert_eq!(init["result"]["serverInfo"]["name"], "octryx");
    let listed = mcp.request("tools/list", json!({}));
    assert_eq!(listed["result"]["tools"], json!([]));
    let call = mcp.request(
        "tools/call",
        json!({ "name": tools::STATUS, "arguments": {} }),
    );
    assert_eq!(call["result"]["isError"], true);
    let body = tool_text(&call);
    let msg = body["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("indisponível") || msg.contains("não está rodando"),
        "{msg}"
    );
    assert!(!dir.path().join("octryxd.sock").exists());
}

#[test]
fn missing_token_lists_empty_and_rejects_calls() {
    let daemon = FakeDaemon::start();
    let mut mcp = McpProc::start(daemon.data_dir(), None);
    mcp.handshake();
    assert_eq!(
        tool_names(&mcp.request("tools/list", json!({}))),
        Vec::<String>::new()
    );
    let call = mcp.request(
        "tools/call",
        json!({ "name": tools::STATUS, "arguments": {} }),
    );
    assert_eq!(call["result"]["isError"], true);
    let body = tool_text(&call);
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("OCTRYX_SESSION_TOKEN"),
        "{body}"
    );
}

fn git_head_repo(dir: &Path) -> String {
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Octryx")
            .env("GIT_AUTHOR_EMAIL", "octryx@example.com")
            .env("GIT_COMMITTER_NAME", "Octryx")
            .env("GIT_COMMITTER_EMAIL", "octryx@example.com")
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    git(&["init", "-q"]);
    git(&["config", "user.name", "Octryx"]);
    git(&["config", "user.email", "octryx@example.com"]);
    fs::write(dir.join("ok.txt"), "ok\n").unwrap();
    git(&["add", "ok.txt"]);
    git(&["commit", "-q", "-m", "init"]);
    let hash = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&hash.stdout).trim().to_string()
}

#[test]
fn submit_sends_git_head_and_report_progress_signals() {
    let daemon = FakeDaemon::start();
    let repo = TempDir::new().unwrap();
    let commit = git_head_repo(repo.path());

    let mut worker = McpProc::start_in(daemon.data_dir(), Some("tok-worker"), Some(repo.path()));
    worker.handshake();

    let submit = worker.request(
        "tools/call",
        json!({
            "name": tools::SUBMIT,
            "arguments": { "summary": "pronto" }
        }),
    );
    assert_ne!(submit["result"]["isError"], true);
    let submit_body = tool_text(&submit);
    assert_eq!(submit_body["task_id"], "TASK-B2");
    assert_eq!(submit_body["unread"], 0);

    let progress = worker.request(
        "tools/call",
        json!({
            "name": tools::REPORT_PROGRESS,
            "arguments": { "note": "meio do caminho" }
        }),
    );
    assert_ne!(progress["result"]["isError"], true);

    let calls = daemon.calls.lock().unwrap().clone();
    let signals: Vec<&Value> = calls
        .iter()
        .filter(|(m, _)| m == METHOD_TASK_SIGNAL)
        .map(|(_, p)| p)
        .collect();
    assert_eq!(signals.len(), 2, "sinais: {calls:?}");
    assert_eq!(signals[0]["token"], "tok-worker");
    assert_eq!(signals[0]["signal"]["kind"], "submitted");
    assert_eq!(signals[0]["signal"]["commit"], commit);
    assert_eq!(signals[0]["signal"]["summary"], "pronto");
    assert_eq!(signals[1]["signal"]["kind"], "progress");
    assert_eq!(signals[1]["signal"]["note"], "meio do caminho");
}

#[test]
fn pause_end_and_handoff_call_the_right_daemon_methods() {
    let daemon = FakeDaemon::start();
    let mut lead = McpProc::start(daemon.data_dir(), Some("tok-lead"));
    lead.handshake();

    let pause = lead.request(
        "tools/call",
        json!({ "name": tools::PAUSE_RUN, "arguments": {} }),
    );
    assert_ne!(pause["result"]["isError"], true, "{pause}");

    let end = lead.request(
        "tools/call",
        json!({ "name": tools::END_RUN, "arguments": {} }),
    );
    assert_ne!(end["result"]["isError"], true, "{end}");

    let handoff = lead.request(
        "tools/call",
        json!({
            "name": tools::HANDOFF_DONE,
            "arguments": { "path": ".octryx/handoff.md" }
        }),
    );
    assert_ne!(handoff["result"]["isError"], true, "{handoff}");
    drop(lead);

    let mut worker = McpProc::start(daemon.data_dir(), Some("tok-worker"));
    worker.handshake();
    let worker_handoff = worker.request(
        "tools/call",
        json!({
            "name": tools::HANDOFF_DONE,
            "arguments": { "path": ".octryx/handoff.md" }
        }),
    );
    assert_ne!(
        worker_handoff["result"]["isError"], true,
        "{worker_handoff}"
    );
    drop(worker);

    let calls = daemon.calls.lock().unwrap().clone();
    let pause_params = calls
        .iter()
        .find(|(m, _)| m == METHOD_RUN_PAUSE)
        .map(|(_, p)| p)
        .expect("run.pause");
    assert_eq!(pause_params["token"], "tok-lead");
    assert_eq!(pause_params["reason"], "user_pause");
    assert!(pause_params.get("run_id").is_none() || pause_params["run_id"].is_null());

    let end_params = calls
        .iter()
        .find(|(m, _)| m == METHOD_RUN_END)
        .map(|(_, p)| p)
        .expect("run.end");
    assert_eq!(end_params["token"], "tok-lead");
    assert!(end_params.get("run_id").is_none() || end_params["run_id"].is_null());
    assert!(
        !calls.iter().any(|(m, _)| m == METHOD_RUN_LIST),
        "end_run não deve chamar run.list: {calls:?}"
    );

    let handoffs: Vec<&Value> = calls
        .iter()
        .filter(|(m, _)| m == METHOD_AGENT_HANDOFF_DONE)
        .map(|(_, p)| p)
        .collect();
    assert_eq!(handoffs.len(), 2, "{calls:?}");
    assert_eq!(handoffs[0]["token"], "tok-lead");
    assert_eq!(handoffs[0]["path"], ".octryx/handoff.md");
    assert_eq!(handoffs[1]["token"], "tok-worker");
}

struct ConfigGuard {
    path: PathBuf,
    original: Option<Vec<u8>>,
    existed: bool,
    before: Option<String>,
}

impl ConfigGuard {
    fn snapshot(path: PathBuf) -> Self {
        let (existed, original, before) = match fs::read(&path) {
            Ok(bytes) => {
                let sum = shasum_hex(&bytes);
                (true, Some(bytes), Some(sum))
            }
            Err(_) => (false, None, None),
        };
        Self {
            path,
            original,
            existed,
            before,
        }
    }

    fn restore(&self) {
        if self.existed {
            if let Some(bytes) = &self.original {
                let _ = fs::write(&self.path, bytes);
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn assert_restored(&self) {
        self.restore();
        match (self.existed, fs::read(&self.path)) {
            (true, Ok(now)) => {
                let after = shasum_hex(&now);
                assert_eq!(
                    self.before.as_deref(),
                    Some(after.as_str()),
                    "config global do harness não voltou ao shasum original"
                );
            }
            (false, Ok(_)) => panic!("teste criou config global do harness"),
            (true, Err(_)) => panic!("config global do harness sumiu"),
            (false, Err(_)) => {}
        }
    }
}

impl Drop for ConfigGuard {
    fn drop(&mut self) {
        if self.existed {
            if let Some(bytes) = &self.original {
                let _ = fs::write(&self.path, bytes);
            }
        } else if self.path.exists() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn shasum_hex(bytes: &[u8]) -> String {
    Command::new("shasum")
        .arg("-a")
        .arg("256")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child.stdin.take().unwrap().write_all(bytes)?;
            let out = child.wait_with_output()?;
            Ok(String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string())
        })
        .unwrap_or_default()
}

fn home_path(rel: &str) -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into())).join(rel)
}

#[ignore = "requer harness claude autenticado; não usar auto-aprovação"]
#[test]
fn real_claude_lists_octryx_tools_via_mcp_config() {
    let which = Command::new("which").arg("claude").output().unwrap();
    assert!(
        which.status.success(),
        "claude precisa estar no PATH (autenticado, sem auto-aprovação)"
    );

    let claude_json = ConfigGuard::snapshot(home_path(".claude.json"));
    let daemon = FakeDaemon::start();
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("mcp-config.json");
    let cfg = json!({
        "mcpServers": {
            "octryx": {
                "command": octryx_bin().display().to_string(),
                "args": ["mcp"],
                "env": {
                    "OCTRYX_SESSION_TOKEN": "tok-lead",
                    "OCTRYX_DATA_DIR": daemon.data_dir().display().to_string()
                },
                "timeout": 300_000
            }
        }
    });
    fs::write(
        &cfg_path,
        format!("{}\n", serde_json::to_string_pretty(&cfg).unwrap()),
    )
    .unwrap();
    let mut perms = fs::metadata(&cfg_path).unwrap().permissions();
    perms.set_mode(0o600);
    let _ = fs::set_permissions(&cfg_path, perms);

    let prompt = "List every MCP tool name provided by the octryx server. Do not call any tool. Reply with a comma-separated list of names only.";
    let mut child = Command::new("claude")
        .args([
            "-p",
            "--output-format",
            "json",
            "--mcp-config",
            cfg_path.to_str().unwrap(),
            "--strict-mcp-config",
            "--",
            prompt,
        ])
        .current_dir(tmp.path())
        .env("OCTRYX_SESSION_TOKEN", "tok-lead")
        .env("OCTRYX_DATA_DIR", daemon.data_dir())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("claude -p");
    let deadline = Instant::now() + Duration::from_secs(90);
    let out = loop {
        if let Some(status) = child.try_wait().unwrap() {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            if let Some(mut s) = child.stdout.take() {
                let _ = std::io::Read::read_to_end(&mut s, &mut stdout);
            }
            if let Some(mut s) = child.stderr.take() {
                let _ = std::io::Read::read_to_end(&mut s, &mut stderr);
            }
            break std::process::Output {
                status,
                stdout,
                stderr,
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("claude -p excedeu 90s");
        }
        thread::sleep(Duration::from_millis(50));
    };

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{stdout}\n{stderr}");
    assert!(
        out.status.success(),
        "claude -p falhou (sanitizado, len stdout={} stderr={})",
        stdout.len(),
        stderr.len()
    );

    let looks_like_tools = ["send", "ask", "reply", "spawn_agent", "create_task"]
        .iter()
        .all(|name| combined.contains(name));
    assert!(
        looks_like_tools,
        "claude não listou as tools do Octryx (len={})",
        combined.len()
    );

    claude_json.assert_restored();
}

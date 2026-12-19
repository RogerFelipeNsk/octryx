use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::Event;
use octryx_core::api::{
    ApprovalDecideParams, ApprovalListResult, ApprovalOutcome, HookAction, HookReportResult,
    METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_HOOK_REPORT, METHOD_RUN_PAUSE,
    METHOD_SESSION_KILL, METHOD_SESSION_SPAWN, SessionSpawnResult,
};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn git_init(dir: &Path) {
    let status = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git init");
    assert!(status.success(), "git init falhou");
}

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

async fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = fs::read_to_string(path)
            && !content.trim().is_empty()
        {
            return content;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timeout aguardando arquivo '{}'", path.display());
}

async fn wait_for_pending_count(client: &mut RpcClient, expected: usize) -> ApprovalListResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let resp = client
            .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
            .await;
        assert!(
            resp.get("error").is_none(),
            "approval.list falhou: {resp:?}"
        );
        let list: ApprovalListResult = serde_json::from_value(resp["result"].clone()).unwrap();
        if list.pending.len() >= expected {
            return list;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timeout aguardando {expected} aprovações pendentes; obtido: {:?}",
            list.pending
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn approval_queue_approve_deny_with_note_timeout_and_non_blocking() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        // O worker roda no sandbox (EXEC-013) e não grava no data_dir.
        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("claude_token.txt");
        let fake_claude = workdir.join("fake_claude.py");
        write_exec_script(
            &fake_claude,
            r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(20)
"#,
        );

        let notify_log = data_dir.path().join("notify.jsonl");
        let notify_script = data_dir.path().join("notify.py");
        write_exec_script(
            &notify_script,
            &format!(
                r#"#!/usr/bin/env python3
import json, sys
with open({:?}, "a") as f:
    f.write(json.dumps({{"title": sys.argv[1], "message": sys.argv[2]}}) + "\n")
"#,
                notify_log.display().to_string()
            ),
        );

        fs::write(
            workdir.join("octryx.toml"),
            format!(
                r#"[policy]
approval_timeout_seconds = 1

[notify]
command = ["{}", "{{title}}", "{{message}}"]
on = ["approval.requested"]

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
                notify_script.display(),
                fake_claude.display(),
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();

        let mut conn_a = RpcClient::connect(daemon.socket_path()).await;
        let mut conn_b = RpcClient::connect(daemon.socket_path()).await;
        let mut conn_c = RpcClient::connect(daemon.socket_path()).await;

        let spawn_resp = conn_b
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-w1",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");
        let spawned: SessionSpawnResult =
            serde_json::from_value(spawn_resp["result"].clone()).unwrap();
        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;

        // 1. Duas chamadas `ask` concorrentes não bloqueiam o daemon e respeitam ordem FIFO.
        let sock_path_a = daemon.socket_path().to_path_buf();
        let tok_a = token.clone();
        let hook_a = tokio::spawn(async move {
            let mut client = RpcClient::connect(&sock_path_a).await;
            client
                .call(
                    METHOD_HOOK_REPORT,
                    serde_json::json!({
                        "token": tok_a,
                        "harness": "claude-code",
                        "event": "PreToolUse",
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf ./build" } },
                    }),
                )
                .await
        });

        let list1 = wait_for_pending_count(&mut conn_b, 1).await;
        let req1 = &list1.pending[0];
        assert_eq!(req1.session_id, spawned.session_id);
        assert_eq!(req1.tool, "Bash");
        assert_eq!(req1.summary, "rm -rf ./build");

        let sock_path_c = daemon.socket_path().to_path_buf();
        let tok_c = token.clone();
        let hook_c = tokio::spawn(async move {
            let mut client = RpcClient::connect(&sock_path_c).await;
            client
                .call(
                    METHOD_HOOK_REPORT,
                    serde_json::json!({
                        "token": tok_c,
                        "harness": "claude-code",
                        "event": "PreToolUse",
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "git branch -D old" } },
                    }),
                )
                .await
        });

        let list2 = wait_for_pending_count(&mut conn_b, 2).await;
        assert_eq!(list2.pending[0].approval_id, req1.approval_id);
        let req2 = &list2.pending[1];
        assert_eq!(req2.summary, "git branch -D old");

        // Outras chamadas no daemon respondem imediatamente enquanto os hooks esperam.
        let ping = conn_c.call("system.ping", serde_json::json!({})).await;
        assert!(ping.get("error").is_none(), "ping bloqueado: {ping:?}");

        // Notificação de approval.requested foi disparada.
        // Os dois pedidos notificam em paralelo: espera a linha do primeiro, não só o arquivo.
        let notify_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let notify_raw = loop {
            let raw = fs::read_to_string(&notify_log).unwrap_or_default();
            if raw.contains("rm -rf ./build") || tokio::time::Instant::now() >= notify_deadline {
                break raw;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(notify_raw.contains("rm -rf ./build"), "{notify_raw}");

        // Aprovar o primeiro pedido libera o hook A com Allow.
        let approve_resp = conn_b
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::to_value(ApprovalDecideParams {
                    approval_id: req1.approval_id.clone(),
                    approve: true,
                    note: None,
                })
                .unwrap(),
            )
            .await;
        assert!(approve_resp.get("error").is_none(), "{approve_resp:?}");
        let out1: ApprovalOutcome = serde_json::from_value(approve_resp["result"].clone()).unwrap();
        assert!(out1.approved);
        assert_eq!(out1.decided_by, "human");

        let hook_a_resp = hook_a.await.unwrap();
        let hook_a_res: HookReportResult =
            serde_json::from_value(hook_a_resp["result"].clone()).unwrap();
        assert_eq!(hook_a_res.decision.unwrap().action, HookAction::Allow);

        // Negar o segundo pedido com nota libera o hook C com Deny contendo a nota.
        let deny_resp = conn_b
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::to_value(ApprovalDecideParams {
                    approval_id: req2.approval_id.clone(),
                    approve: false,
                    note: Some("use git branch -d".to_string()),
                })
                .unwrap(),
            )
            .await;
        assert!(deny_resp.get("error").is_none(), "{deny_resp:?}");
        let out2: ApprovalOutcome = serde_json::from_value(deny_resp["result"].clone()).unwrap();
        assert!(!out2.approved);
        assert_eq!(out2.note.as_deref(), Some("use git branch -d"));

        let hook_c_resp = hook_c.await.unwrap();
        let hook_c_res: HookReportResult =
            serde_json::from_value(hook_c_resp["result"].clone()).unwrap();
        let dec2 = hook_c_res.decision.unwrap();
        assert_eq!(dec2.action, HookAction::Deny);
        assert!(
            dec2.reason.contains("use git branch -d"),
            "motivo deveria incluir a nota: {dec2:?}"
        );

        // 2. Expiração por timeout (approval_timeout_seconds = 1).
        let hook_exp = conn_a
            .call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": token,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "tool_name": "Bash", "tool_input": { "command": "git checkout main" } },
                }),
            )
            .await;
        assert!(hook_exp.get("error").is_none(), "{hook_exp:?}");
        let exp_res: HookReportResult =
            serde_json::from_value(hook_exp["result"].clone()).unwrap();
        assert_eq!(exp_res.decision.unwrap().action, HookAction::Deny);

        let after_exp: ApprovalListResult = serde_json::from_value(
            conn_b
                .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(after_exp.pending.is_empty());

        let expired_evs: Vec<Event> = serde_json::from_value(
            conn_b
                .call(
                    "events.list",
                    serde_json::json!({ "filter": "approvals.*.expired", "limit": 10 }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(expired_evs.len(), 1);
        let exp_outcome: ApprovalOutcome =
            serde_json::from_value(expired_evs[0].payload.clone()).unwrap();
        assert!(!exp_outcome.approved);
        assert_eq!(exp_outcome.decided_by, "timeout");

        let _ = conn_b
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": spawned.session_id }),
            )
            .await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste approval_queue excedeu timeout");
}

#[tokio::test]
async fn pause_run_denies_pending_approvals_and_clears_queue() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);
        Command::new("git")
            .args(["commit", "--quiet", "--allow-empty", "-m", "init"])
            .env("GIT_AUTHOR_NAME", "Example")
            .env("GIT_AUTHOR_EMAIL", "example@example.com")
            .env("GIT_COMMITTER_NAME", "Example")
            .env("GIT_COMMITTER_EMAIL", "example@example.com")
            .current_dir(workdir)
            .status()
            .unwrap();

        let token_file = data_dir.path().join("lead_token.txt");
        let fake_claude = workdir.join("fake_claude.py");
        write_exec_script(
            &fake_claude,
            r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(20)
"#,
        );

        fs::write(
            workdir.join("octryx.toml"),
            format!(
                r#"[notify]
command = []

[pause]
grace_seconds = 1

[policy]
approval_timeout_seconds = 60

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
                fake_claude.display(),
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();

        let mut conn_b = RpcClient::connect(daemon.socket_path()).await;
        let spawn_resp = conn_b
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "lead",
                    "session_id": "apr-lead",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");
        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;

        let sock_path = daemon.socket_path().to_path_buf();
        let hook_task = tokio::spawn(async move {
            let mut client = RpcClient::connect(&sock_path).await;
            client
                .call(
                    METHOD_HOOK_REPORT,
                    serde_json::json!({
                        "token": token,
                        "harness": "claude-code",
                        "event": "PreToolUse",
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf ./tmp_dir" } },
                    }),
                )
                .await
        });

        let pending = wait_for_pending_count(&mut conn_b, 1).await;
        assert_eq!(pending.pending.len(), 1);

        let pause_resp = conn_b
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-apr-lead", "reason": "user_pause" }),
            )
            .await;
        assert!(pause_resp.get("error").is_none(), "{pause_resp:?}");

        let hook_resp = hook_task.await.unwrap();
        let hook_res: HookReportResult =
            serde_json::from_value(hook_resp["result"].clone()).unwrap();
        assert_eq!(hook_res.decision.unwrap().action, HookAction::Deny);

        let list_after: ApprovalListResult = serde_json::from_value(
            conn_b
                .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(list_after.pending.is_empty());

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste pause_run_denies_pending_approvals excedeu timeout");
}

#[tokio::test]
async fn session_kill_denies_pending_approvals_and_unknown_id_returns_not_found() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        // O worker roda no sandbox (EXEC-013) e não grava no data_dir.
        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("w_token.txt");
        let fake_claude = workdir.join("fake_claude.py");
        write_exec_script(
            &fake_claude,
            r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(20)
"#,
        );

        fs::write(
            workdir.join("octryx.toml"),
            format!(
                r#"[notify]
command = []

[policy]
approval_timeout_seconds = 60

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
                fake_claude.display(),
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();

        let mut conn_b = RpcClient::connect(daemon.socket_path()).await;
        let missing = conn_b
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::json!({ "approval_id": "apr-missing", "approve": true }),
            )
            .await;
        assert_eq!(missing["error"]["code"], octryxd::error::RPC_ERR_NOT_FOUND);

        let spawn_resp = conn_b
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-w-exit",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");
        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;

        let sock_path = daemon.socket_path().to_path_buf();
        let hook_task = tokio::spawn(async move {
            let mut client = RpcClient::connect(&sock_path).await;
            client
                .call(
                    METHOD_HOOK_REPORT,
                    serde_json::json!({
                        "token": token,
                        "harness": "claude-code",
                        "event": "PreToolUse",
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf ./tmp_dir" } },
                    }),
                )
                .await
        });

        let pending = wait_for_pending_count(&mut conn_b, 1).await;
        assert_eq!(pending.pending.len(), 1);

        let kill_resp = conn_b
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": "apr-w-exit" }),
            )
            .await;
        assert!(kill_resp.get("error").is_none(), "{kill_resp:?}");

        let hook_resp = hook_task.await.unwrap();
        let hook_res: HookReportResult =
            serde_json::from_value(hook_resp["result"].clone()).unwrap();
        assert_eq!(hook_res.decision.unwrap().action, HookAction::Deny);

        let list_after: ApprovalListResult = serde_json::from_value(
            conn_b
                .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(list_after.pending.is_empty());

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste session_kill_denies_pending_approvals excedeu timeout");
}

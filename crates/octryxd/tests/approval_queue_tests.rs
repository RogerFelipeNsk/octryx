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
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf /nonexistent-octryx-outside/build" } },
                    }),
                )
                .await
        });

        let list1 = wait_for_pending_count(&mut conn_b, 1).await;
        let req1 = &list1.pending[0];
        assert_eq!(req1.session_id, spawned.session_id);
        assert_eq!(req1.tool, "Bash");
        assert_eq!(req1.summary, "rm -rf /nonexistent-octryx-outside/build");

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
            if raw.contains(&req1.approval_id) && raw.contains(&req2.approval_id)
                || tokio::time::Instant::now() >= notify_deadline
            {
                break raw;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert!(
            notify_raw.contains(&req1.approval_id) && notify_raw.contains(&req2.approval_id)
                && notify_raw.contains("octryx approvals")
                && !notify_raw.contains(&req1.summary) && !notify_raw.contains(&req2.summary),
            "{notify_raw}"
        );

        // A revisão de um prazo divergente não consome o pedido.
        let stale = conn_b.call(METHOD_APPROVAL_DECIDE,serde_json::json!({
            "approval_id":req1.approval_id, "approve":true, "expected_late":true
        })).await;
        assert!(stale.get("error").is_some(), "{stale:?}");

        // Aprovar o primeiro pedido libera o hook A com Allow.
        let approve_resp = conn_b
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::to_value(ApprovalDecideParams {
                    expected_late: Some(false),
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
                    expected_late: None,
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

        // 2. Expiração por timeout (approval_timeout_seconds = 1): hook nega, mas pedido continua ABERTO.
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
        let exp_dec = exp_res.decision.unwrap();
        assert_eq!(exp_dec.action, HookAction::Deny);

        let after_exp: ApprovalListResult = serde_json::from_value(
            conn_b
                .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(after_exp.pending.len(), 1);
        let open_req = &after_exp.pending[0];
        assert!(open_req.waiting_decision);
        assert!(
            exp_dec.reason.contains(&open_req.approval_id),
            "{}",
            exp_dec.reason
        );
        assert!(
            exp_dec
                .reason
                .contains("não tente o mesmo efeito por outro comando"),
            "{}",
            exp_dec.reason
        );
        assert!(
            exp_dec.reason.contains("espere a mensagem do runtime"),
            "{}",
            exp_dec.reason
        );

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
lead_sandbox = "none"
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
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf /nonexistent-octryx-outside/tmp_dir" } },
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
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf /nonexistent-octryx-outside/tmp_dir" } },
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

#[tokio::test]
async fn long_command_full_in_list_and_truncated_cannot_be_approved() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("tok.txt");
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
worker_sandbox = "none"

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

        let mut conn = RpcClient::connect(daemon.socket_path()).await;
        let spawn = conn
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-long",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn.get("error").is_none(), "{spawn:?}");
        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;

        // Comando longo (abaixo de 16 KiB) aparece inteiro, com segredo mascarado e controles visíveis.
        let long_cmd = format!(
            "rm -rf /nonexistent-octryx-outside/build # {}\n\x1b[31m{token}\x1b[0m FIM_EXATO",
            "x".repeat(400)
        );
        let _ = conn
            .call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": token,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": {
                        "cwd": workdir.display().to_string(),
                        "tool_name": "Bash",
                        "tool_input": { "command": long_cmd }
                    },
                }),
            )
            .await;

        let list = wait_for_pending_count(&mut conn, 1).await;
        let req = &list.pending[0];
        assert!(!req.command_truncated);
        assert!(req.command.contains("FIM_EXATO"), "{}", req.command);
        assert!(req.command.contains("\\n\\x1b[31m<redacted>\\x1b[0m"));
        assert!(!req.command.contains(&token));
        assert_eq!(req.workdir, workdir.display().to_string());
        assert!(req.rule.is_some());
        assert_eq!(req.targets, vec!["/nonexistent-octryx-outside/build"]);
        assert!(req.waiting_decision);

        // Notificação continua curta.
        let notify_raw = fs::read_to_string(&notify_log).unwrap_or_default();
        let notify_val: Value = serde_json::from_str(notify_raw.lines().next().unwrap()).unwrap();
        assert!(notify_val["message"].as_str().unwrap().chars().count() <= 210);

        // Comando acima de 16 KiB é marcado como cortado e NÃO pode ser aprovado, só negado.
        let huge_cmd = format!(
            "rm -rf /nonexistent-octryx-outside/huge # {}",
            "y".repeat(17 * 1024)
        );
        let _ = conn
            .call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": token,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": {
                        "cwd": workdir.display().to_string(),
                        "tool_name": "Bash",
                        "tool_input": { "command": huge_cmd }
                    },
                }),
            )
            .await;

        let list2 = wait_for_pending_count(&mut conn, 2).await;
        let huge_req = list2
            .pending
            .iter()
            .find(|r| r.approval_id != req.approval_id)
            .unwrap();
        assert!(huge_req.command_truncated);
        assert!(huge_req.command.len() <= 16 * 1024);

        let approve_err = conn
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::json!({ "approval_id": huge_req.approval_id, "approve": true }),
            )
            .await;
        assert!(
            approve_err.get("error").is_some(),
            "pedido cortado não pode ser aprovado: {approve_err:?}"
        );

        // Pedido cortado continua aberto para ser negado.
        let deny_ok = conn
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::json!({ "approval_id": huge_req.approval_id, "approve": false, "note": "cortado" }),
            )
            .await;
        assert!(deny_ok.get("error").is_none(), "{deny_ok:?}");

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste long_command excedeu timeout");
}

#[tokio::test]
async fn late_approval_single_use_scope_duplicate_and_runtime_messages() {
    tokio::time::timeout(Duration::from_secs(25), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("tok.txt");
        let fake_claude = workdir.join("fake_claude.py");
        write_exec_script(
            &fake_claude,
            r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(25)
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
worker_sandbox = "none"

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
        let mut conn = RpcClient::connect(daemon.socket_path()).await;

        let spawn_w1 = conn
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-scope-w1",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn_w1.get("error").is_none(), "{spawn_w1:?}");
        let tok1 = wait_for_file(&token_file, Duration::from_secs(5)).await;

        // Esvazia TOK_OUT antes do spawn do segundo worker.
        fs::write(&token_file, "").unwrap();
        let spawn_w2 = conn
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-scope-w2",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn_w2.get("error").is_none(), "{spawn_w2:?}");
        let tok2 = wait_for_file(&token_file, Duration::from_secs(5)).await;

        let cmd = "rm -rf /nonexistent-octryx-outside/scope_dir";
        let cwd1 = workdir.display().to_string();

        // 1. Primeiro hook expira e fica aberto.
        let r1: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok1,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": cwd1, "tool_name": "Bash", "tool_input": { "command": cmd } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(r1.decision.as_ref().unwrap().action, HookAction::Deny);

        let list = wait_for_pending_count(&mut conn, 1).await;
        let apr_id = list.pending[0].approval_id.clone();

        // 2. Repetição do mesmo comando com pedido aberto NÃO duplica nem renotifica.
        let r_dup: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok1,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": cwd1, "tool_name": "Bash", "tool_input": { "command": cmd } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        let dup_dec = r_dup.decision.unwrap();
        assert_eq!(dup_dec.action, HookAction::Deny);
        assert!(dup_dec.reason.contains(&apr_id), "{}", dup_dec.reason);

        let list_dup: ApprovalListResult = serde_json::from_value(
            conn.call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(list_dup.pending.len(), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let notify_count = fs::read_to_string(&notify_log)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(notify_count, 1, "não deveria renotificar pedido repetido");

        // 3. Aprovação tardia com nota envia mensagem fixa do runtime e cria liberação de uso único.
        let decide = conn
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::to_value(ApprovalDecideParams {
                    expected_late: None,
                    approval_id: apr_id.clone(),
                    approve: true,
                    note: Some("uma vez só".into()),
                })
                .unwrap(),
            )
            .await;
        assert!(decide.get("error").is_none(), "{decide:?}");

        let msgs: Vec<Event> = serde_json::from_value(
            conn.call(
                "events.list",
                serde_json::json!({ "filter": "msgs.apr-scope-w1", "limit": 20 }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        let body = msgs
            .iter()
            .find_map(|e| e.payload["body"].as_str())
            .expect("mensagem do runtime não encontrada");
        for label in [
            "decisão: aprovado",
            &format!("pedido: {apr_id}"),
            "escopo:",
            "instrução do humano: uma vez só",
            "próximo passo:",
        ] {
            assert!(body.contains(label), "faltou {label:?} em {body}");
        }

        // 4. Comando diferente, pasta diferente e sessão diferente NÃO usam a liberação.
        let diff_cmd: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok1,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": cwd1, "tool_name": "Bash", "tool_input": { "command": "rm -rf /nonexistent-octryx-outside/scope_dir " } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(diff_cmd.decision.unwrap().action, HookAction::Deny);

        let diff_cwd: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok1,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": format!("{cwd1}/other"), "tool_name": "Bash", "tool_input": { "command": cmd } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(diff_cwd.decision.unwrap().action, HookAction::Deny);

        let diff_sess: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok2,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": cwd1, "tool_name": "Bash", "tool_input": { "command": cmd } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(diff_sess.decision.unwrap().action, HookAction::Deny);

        // 5. Hook idêntico consome a liberação e passa UMA vez.
        let pass: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok1,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": cwd1, "tool_name": "Bash", "tool_input": { "command": cmd } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        let pass_dec = pass.decision.unwrap();
        assert_eq!(pass_dec.action, HookAction::Allow);
        assert!(pass_dec.reason.contains("uma vez só"));

        // 6. Segunda execução idêntica não tem mais liberação: volta a negar.
        let second: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": tok1,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": cwd1, "tool_name": "Bash", "tool_input": { "command": cmd } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(second.decision.unwrap().action, HookAction::Deny);

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste late_approval excedeu timeout");
}

#[tokio::test]
async fn agent_cannot_decide_and_restart_cancels_open_approvals_without_grants() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("tok.txt");
        let agent_resp_file = out_tmp.path().join("agent_decide.json");
        let fake_claude = workdir.join("fake_claude.py");
        write_exec_script(
            &fake_claude,
            r#"#!/usr/bin/env python3
import json, os, socket, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sock_path = os.environ.get("OCTRYX_CONTROL_SOCKET", "")
out_path = os.environ.get("DECIDE_OUT", "")
time.sleep(0.3)
if sock_path and out_path:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock_path)
    req = {"jsonrpc": "2.0", "id": 1, "method": "approval.decide", "params": {"approval_id": "apr-fake", "approve": True}}
    s.sendall((json.dumps(req) + "\n").encode())
    resp = s.recv(4096).decode()
    s.close()
    with open(out_path, "w") as f:
        f.write(resp)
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
approval_timeout_seconds = 1
worker_sandbox = "none"

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT", "DECIDE_OUT", "OCTRYX_CONTROL_SOCKET"]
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
        let mut conn = RpcClient::connect(daemon.socket_path()).await;

        let spawn = conn
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-sec-w",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": {
                        "TOKEN_OUT": token_file.display().to_string(),
                        "DECIDE_OUT": agent_resp_file.display().to_string(),
                        "OCTRYX_CONTROL_SOCKET": daemon.socket_path().display().to_string(),
                    },
                }),
            )
            .await;
        assert!(spawn.get("error").is_none(), "{spawn:?}");

        // Agente tenta decidir approval.decide e é recusado.
        let agent_resp_raw = wait_for_file(&agent_resp_file, Duration::from_secs(5)).await;
        let agent_resp: Value = serde_json::from_str(&agent_resp_raw).unwrap();
        assert_eq!(
            agent_resp["error"]["code"],
            octryx_core::api::ERR_FORBIDDEN,
            "agente não pode decidir: {agent_resp:?}"
        );

        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;
        let _ = conn
            .call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": token,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": workdir.display().to_string(), "tool_name": "Bash", "tool_input": { "command": "rm -rf /nonexistent-octryx-outside/open_before_restart" } },
                }),
            )
            .await;
        let pending = wait_for_pending_count(&mut conn, 1).await;
        let open_id = pending.pending[0].approval_id.clone();

        // Simula queda/reinício: outro pedido "requested" fica sem desfecho no bus.
        daemon.shutdown().await.unwrap();
        let daemon2 = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut conn2 = RpcClient::connect(daemon2.socket_path()).await;
        let list_after: ApprovalListResult = serde_json::from_value(
            conn2
                .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(list_after.pending.is_empty());

        let cancelled_evs: Vec<Event> = serde_json::from_value(
            conn2
                .call(
                    "events.list",
                    serde_json::json!({ "filter": format!("approvals.{open_id}.cancelled"), "limit": 5 }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(cancelled_evs.len(), 1);

        // Também testa reconciliação de pedido órfão vindo de crash real (sem evento cancelled).
        let bus = daemon2.bus();
        let orphan_ev = octryx_core::EventBuilder::new(
            octryx_core::Subject::parse("approvals.apr-crash-orphan.requested").unwrap(),
            "requested",
        )
        .payload(serde_json::json!({ "approval_id": "apr-crash-orphan" }))
        .build_with_source(
            octryx_core::Participant::Core,
            octryx_core::EventId::new(),
            chrono::Utc::now(),
        );
        bus.publish(orphan_ev).await.unwrap();
        daemon2.shutdown().await.unwrap();

        let daemon3 = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut conn3 = RpcClient::connect(daemon3.socket_path()).await;
        let orphan_cancelled: Vec<Event> = serde_json::from_value(
            conn3
                .call(
                    "events.list",
                    serde_json::json!({ "filter": "approvals.apr-crash-orphan.cancelled", "limit": 5 }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(orphan_cancelled.len(), 1);
        let orphan_out: ApprovalOutcome =
            serde_json::from_value(orphan_cancelled[0].payload.clone()).unwrap();
        assert_eq!(orphan_out.decided_by, "daemon_restart");
        assert!(!orphan_out.approved);

        daemon3.shutdown().await.unwrap();
    })
    .await
    .expect("teste agent_cannot_decide_and_restart excedeu timeout");
}

#[tokio::test]
async fn on_time_approval_note_uses_runtime_message_for_claude() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("tok.txt");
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
approval_timeout_seconds = 30
worker_sandbox = "none"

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
        let mut conn = RpcClient::connect(daemon.socket_path()).await;

        let spawn = conn
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-note-w",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn.get("error").is_none(), "{spawn:?}");
        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;

        let sock = daemon.socket_path().to_path_buf();
        let tok_clone = token.clone();
        let hook_task = tokio::spawn(async move {
            let mut client = RpcClient::connect(&sock).await;
            client
                .call(
                    METHOD_HOOK_REPORT,
                    serde_json::json!({
                        "token": tok_clone,
                        "harness": "claude-code",
                        "event": "PreToolUse",
                        "payload": { "tool_name": "Bash", "tool_input": { "command": "rm -rf /nonexistent-octryx-outside/note_dir" } },
                    }),
                )
                .await
        });

        let pending = wait_for_pending_count(&mut conn, 1).await;
        let apr_id = pending.pending[0].approval_id.clone();

        let decide = conn
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::to_value(ApprovalDecideParams {
                    expected_late: None,
                    approval_id: apr_id.clone(),
                    approve: true,
                    note: Some("só este diretório".into()),
                })
                .unwrap(),
            )
            .await;
        assert!(decide.get("error").is_none(), "{decide:?}");

        let hook_res: HookReportResult =
            serde_json::from_value(hook_task.await.unwrap()["result"].clone()).unwrap();
        assert_eq!(hook_res.decision.unwrap().action, HookAction::Allow);

        let msgs: Vec<Event> = serde_json::from_value(
            conn.call(
                "events.list",
                serde_json::json!({ "filter": "msgs.apr-note-w", "limit": 10 }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        let body = msgs
            .iter()
            .find_map(|e| e.payload["body"].as_str())
            .expect("nota de aprovação deveria virar mensagem do runtime no claude-code");
        assert!(body.contains("só este diretório"), "{body}");

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste on_time_approval_note excedeu timeout");
}

#[tokio::test]
async fn expired_stays_open_and_session_kill_cancels_it() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let out_tmp = TempDir::new().unwrap();
        let token_file = out_tmp.path().join("tok.txt");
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
approval_timeout_seconds = 1
worker_sandbox = "none"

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
        let mut conn = RpcClient::connect(daemon.socket_path()).await;

        let spawn = conn
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "claude",
                    "role": "worker",
                    "session_id": "apr-exp-kill",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": { "TOKEN_OUT": token_file.display().to_string() },
                }),
            )
            .await;
        assert!(spawn.get("error").is_none(), "{spawn:?}");
        let token = wait_for_file(&token_file, Duration::from_secs(5)).await;

        let exp_res: HookReportResult = serde_json::from_value(
            conn.call(
                METHOD_HOOK_REPORT,
                serde_json::json!({
                    "token": token,
                    "harness": "claude-code",
                    "event": "PreToolUse",
                    "payload": { "cwd": workdir.display().to_string(), "tool_name": "Bash", "tool_input": { "command": "git checkout main" } },
                }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        let exp_dec = exp_res.decision.unwrap();
        assert_eq!(exp_dec.action, HookAction::Deny);

        let list = wait_for_pending_count(&mut conn, 1).await;
        let open_id = list.pending[0].approval_id.clone();
        assert!(list.pending[0].waiting_decision);
        assert!(exp_dec.reason.contains(&open_id), "{}", exp_dec.reason);
        assert!(
            exp_dec
                .reason
                .contains("não tente o mesmo efeito por outro comando"),
            "{}",
            exp_dec.reason
        );
        assert!(
            exp_dec.reason.contains("espere a mensagem do runtime"),
            "{}",
            exp_dec.reason
        );

        let kill = conn
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": "apr-exp-kill" }),
            )
            .await;
        assert!(kill.get("error").is_none(), "{kill:?}");

        let list_after: ApprovalListResult = serde_json::from_value(
            conn.call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(list_after.pending.is_empty());

        let cancelled: Vec<Event> = serde_json::from_value(
            conn.call(
                "events.list",
                serde_json::json!({ "filter": format!("approvals.{open_id}.cancelled"), "limit": 5 }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(cancelled.len(), 1);

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste expired_stays_open_and_session_kill_cancels_it excedeu timeout");
}

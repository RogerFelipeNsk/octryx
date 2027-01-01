use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::Event;
use octryx_core::api::{
    AgentCommandDecisionPayload, ApprovalDecideParams, ApprovalListResult, ERR_SPAWN_FAILED,
    HookAction, HookReportResult, METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_HOOK_REPORT,
    METHOD_SESSION_LIST, METHOD_SESSION_SPAWN,
};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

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

async fn spawn_and_read_token(
    rpc: &mut RpcClient,
    profile: &str,
    session_id: &str,
    workdir: &Path,
    token_file: &Path,
) -> String {
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());
    env.insert("TOKEN_OUT".to_string(), token_file.display().to_string());

    let spawn_resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": profile,
                "role": "worker",
                "workdir": workdir,
                "session_id": session_id,
                "env": env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(token) = fs::read_to_string(token_file)
            && !token.is_empty()
        {
            break token;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "token não foi gravado dentro do timeout"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn write_token_dumper(path: &Path) {
    write_exec_script(
        path,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOKEN_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
for _ in sys.stdin:
    pass
time.sleep(10)
"#,
    );
}

async fn call_hook_and_resolve_ask(
    rpc: &mut RpcClient,
    socket_path: &Path,
    params: Value,
    expected_policy_action: HookAction,
) -> HookReportResult {
    // Cada caso começa com a sessão ativa. Só a pausa por negações pode
    // ter ficado pendente após o caso anterior.
    let list: ApprovalListResult = serde_json::from_value(
        rpc.call(METHOD_APPROVAL_LIST, serde_json::json!({})).await["result"].clone(),
    )
    .unwrap();
    for req in list.pending {
        assert_eq!(req.tool, "octryx:denial_limit");
        let resumed = rpc
            .call(
                METHOD_APPROVAL_DECIDE,
                serde_json::json!({"approval_id": req.approval_id, "approve": true}),
            )
            .await;
        assert!(resumed.get("error").is_none(), "{resumed:?}");
    }
    if expected_policy_action != HookAction::Ask {
        let resp: HookReportResult =
            serde_json::from_value(rpc.call(METHOD_HOOK_REPORT, params).await["result"].clone())
                .unwrap();
        return resp;
    }

    let sock = socket_path.to_path_buf();
    let hook_task = tokio::spawn(async move {
        let mut client = RpcClient::connect(&sock).await;
        client.call(METHOD_HOOK_REPORT, params).await
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let approval_id = loop {
        let list: ApprovalListResult = serde_json::from_value(
            rpc.call(METHOD_APPROVAL_LIST, serde_json::json!({})).await["result"].clone(),
        )
        .unwrap();
        if let Some(req) = list.pending.first() {
            break req.approval_id.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timeout aguardando aprovação pendente"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let decide_resp = rpc
        .call(
            METHOD_APPROVAL_DECIDE,
            serde_json::to_value(ApprovalDecideParams {
                expected_late: None,
                approval_id,
                approve: true,
                note: None,
            })
            .unwrap(),
        )
        .await;
    assert!(decide_resp.get("error").is_none(), "{decide_resp:?}");

    let hook_resp = hook_task.await.unwrap();
    serde_json::from_value(hook_resp["result"].clone()).unwrap()
}

#[tokio::test]
async fn hook_report_pre_tool_use_enforces_default_policy_for_claude_and_agy() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    git_init(workdir);
    // `rm -r build` só é livre para o lead porque o git ignora a pasta.
    fs::write(workdir.join(".gitignore"), "build/\n").unwrap();
    fs::create_dir(workdir.join("build")).unwrap();

    let script = workdir.join("fake_agent.py");
    write_token_dumper(&script);

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[notify]
command = []

[agents.claude]
command = "{cmd}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]

[agents.agy]
command = "{cmd}"
adapter = "antigravity"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
            cmd = script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let tok_claude = spawn_and_read_token(
        &mut rpc,
        "claude",
        "sess-pol-c",
        workdir,
        &out_tmp.path().join("tok_c.txt"),
    )
    .await;
    let tok_agy = spawn_and_read_token(
        &mut rpc,
        "agy",
        "sess-pol-a",
        workdir,
        &out_tmp.path().join("tok_a.txt"),
    )
    .await;

    // 1. Eventos que não são PreToolUse não recebem decision.
    let stop_resp: HookReportResult = serde_json::from_value(
        rpc.call(
            METHOD_HOOK_REPORT,
            serde_json::json!({
                "token": tok_claude,
                "harness": "claude-code",
                "event": "Stop",
                "payload": {
                    "session_id": "session-1",
                    "hook_event_name": "Stop",
                    "stop_hook_active": false
                }
            }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(stop_resp.decision.is_none());

    // 2. Claude Code PreToolUse (Bash + Write/Edit)
    let claude_cases = vec![
        (
            "Bash",
            serde_json::json!({ "command": "git push origin main" }),
            HookAction::Deny,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "git reset --hard HEAD~1" }),
            HookAction::Deny,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "rm -rf ~" }),
            HookAction::Deny,
        ),
        (
            "Write",
            serde_json::json!({ "file_path": "~/.claude/settings.json", "content": "{}" }),
            HookAction::Deny,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "git branch -D x" }),
            HookAction::Ask,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "rm -r /nonexistent-octryx-outside/build" }),
            HookAction::Ask,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "rm -r build" }),
            HookAction::Allow,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "cargo test" }),
            HookAction::Allow,
        ),
        (
            "Bash",
            serde_json::json!({ "command": "git commit -m 'ok'" }),
            HookAction::Allow,
        ),
    ];

    for (tool_name, tool_input, expected_action) in claude_cases {
        let resp = call_hook_and_resolve_ask(
            &mut rpc,
            daemon.socket_path(),
            serde_json::json!({
                "token": tok_claude,
                "harness": "claude-code",
                "event": "PreToolUse",
                "payload": {
                    "session_id": "session-1",
                    "cwd": workdir,
                    "hook_event_name": "PreToolUse",
                    "tool_name": tool_name,
                    "tool_input": tool_input,
                }
            }),
            expected_action,
        )
        .await;
        let decision = resp.decision.expect("PreToolUse deve retornar decision");
        let expected_final = if expected_action == HookAction::Ask {
            HookAction::Allow
        } else {
            expected_action
        };
        assert_eq!(decision.action, expected_final, "tool={tool_name}");
    }

    // 3. Antigravity (agy) PreToolUse (formato toolCall.name + toolCall.args)
    let agy_cases = vec![
        (
            "run_command",
            serde_json::json!({ "CommandLine": "git push" }),
            HookAction::Deny,
        ),
        (
            "write_to_file",
            serde_json::json!({ "TargetFile": "~/.claude/creds.json" }),
            HookAction::Deny,
        ),
        (
            "run_command",
            serde_json::json!({ "CommandLine": "rm -r /nonexistent-octryx-outside/build" }),
            HookAction::Ask,
        ),
        (
            "run_command",
            serde_json::json!({ "CommandLine": "rm -r build" }),
            HookAction::Allow,
        ),
        (
            "run_command",
            serde_json::json!({ "CommandLine": "cargo test" }),
            HookAction::Allow,
        ),
    ];

    for (tool_name, args, expected_action) in agy_cases {
        let resp = call_hook_and_resolve_ask(
            &mut rpc,
            daemon.socket_path(),
            serde_json::json!({
                "token": tok_agy,
                "harness": "agy",
                "event": "PreToolUse",
                "payload": {
                    "conversationId": "conversation-1",
                    "hookEventName": "PreToolUse",
                    "cwd": workdir,
                    "toolCall": {
                        "id": "toolu_01",
                        "name": tool_name,
                        "args": args,
                    },
                    "stepIdx": 5
                }
            }),
            expected_action,
        )
        .await;
        let decision = resp
            .decision
            .expect("agy PreToolUse deve retornar decision");
        let expected_final = if expected_action == HookAction::Ask {
            HookAction::Allow
        } else {
            expected_action
        };
        assert_eq!(decision.action, expected_final, "tool={tool_name}");
    }

    // 4. Verifica eventos agents.<id>.command_decision no log
    let claude_events: Vec<Event> = serde_json::from_value(
        rpc.call(
            "events.list",
            serde_json::json!({ "filter": "agents.sess-pol-c.command_decision", "limit": 50 }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(claude_events.len(), 9);
    let first: AgentCommandDecisionPayload =
        serde_json::from_value(claude_events[0].payload.clone()).unwrap();
    assert_eq!(first.tool, "Bash");
    assert_eq!(first.summary, "git push origin main");
    assert_eq!(first.decision.action, HookAction::Deny);

    let ask_ev: AgentCommandDecisionPayload =
        serde_json::from_value(claude_events[4].payload.clone()).unwrap();
    assert_eq!(ask_ev.decision.action, HookAction::Ask);
    assert!(ask_ev.decision.reason.contains("requer aprovação humana"));

    let agy_events: Vec<Event> = serde_json::from_value(
        rpc.call(
            "events.list",
            serde_json::json!({ "filter": "agents.sess-pol-a.command_decision", "limit": 50 }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(agy_events.len(), 5);
    let agy_first: AgentCommandDecisionPayload =
        serde_json::from_value(agy_events[0].payload.clone()).unwrap();
    assert_eq!(agy_first.tool, "run_command");
    assert_eq!(agy_first.summary, "git push");
    assert_eq!(agy_first.decision.action, HookAction::Deny);

    let agy_ask: AgentCommandDecisionPayload =
        serde_json::from_value(agy_events[2].payload.clone()).unwrap();
    assert_eq!(agy_ask.decision.action, HookAction::Ask);

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn custom_policy_rules_in_octryx_toml_override_defaults() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    git_init(workdir);

    let script = workdir.join("fake_claude.py");
    write_token_dumper(&script);

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[notify]
command = []

[policy]
deny_patterns = ['\bnpm\s+publish\b']
ask_patterns = ['\bcargo\s+clean\b']

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let token = spawn_and_read_token(
        &mut rpc,
        "claude",
        "sess-custom-pol",
        workdir,
        &out_tmp.path().join("tok.txt"),
    )
    .await;

    async fn check_bash(
        rpc: &mut RpcClient,
        socket_path: &Path,
        tok: &str,
        cmd: &str,
        expected_policy_action: HookAction,
    ) -> HookAction {
        call_hook_and_resolve_ask(
            rpc,
            socket_path,
            serde_json::json!({
                "token": tok,
                "harness": "claude-code",
                "event": "PreToolUse",
                "payload": {
                    "hook_event_name": "PreToolUse",
                    "tool_name": "Bash",
                    "tool_input": { "command": cmd }
                }
            }),
            expected_policy_action,
        )
        .await
        .decision
        .unwrap()
        .action
    }

    // Padrão default (git push) deixa de ser deny porque octryx.toml sobrescreveu deny_patterns.
    assert_eq!(
        check_bash(
            &mut rpc,
            daemon.socket_path(),
            &token,
            "git push",
            HookAction::Allow
        )
        .await,
        HookAction::Allow
    );
    assert_eq!(
        check_bash(
            &mut rpc,
            daemon.socket_path(),
            &token,
            "npm publish",
            HookAction::Deny
        )
        .await,
        HookAction::Deny
    );
    assert_eq!(
        check_bash(
            &mut rpc,
            daemon.socket_path(),
            &token,
            "cargo clean",
            HookAction::Ask
        )
        .await,
        HookAction::Allow
    );

    let custom_evs: Vec<Event> = serde_json::from_value(
        rpc.call(
            "events.list",
            serde_json::json!({ "filter": "agents.sess-custom-pol.command_decision", "limit": 10 }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    let clean_ev: AgentCommandDecisionPayload =
        serde_json::from_value(custom_evs[2].payload.clone()).unwrap();
    assert_eq!(clean_ev.decision.action, HookAction::Ask);

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_policy_regex_in_octryx_toml_fails_spawn_without_starting_session() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    git_init(workdir);

    let marker = data_dir.path().join("should_not_exist.txt");
    let script = workdir.join("fake_claude.py");
    write_exec_script(
        &script,
        &format!(
            r#"#!/usr/bin/env python3
with open({marker:?}, "w") as f:
    f.write("spawned")
"#,
            marker = marker.display().to_string()
        ),
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[notify]
command = []

[policy]
deny_patterns = ["[unclosed"]

[agents.claude]
command = "{cmd}"
adapter = "claude-code"
env_allow = ["PATH"]
"#,
            cmd = script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

    let spawn_resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "claude",
                "role": "worker",
                "workdir": workdir,
                "session_id": "sess-invalid-policy",
                "env": env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;

    let err = spawn_resp
        .get("error")
        .expect("spawn com regex inválida na política deve falhar");
    assert_eq!(err["code"].as_i64(), Some(ERR_SPAWN_FAILED));
    let msg = err["message"].as_str().unwrap_or("");
    assert!(
        msg.contains("regex inválida na política") && msg.contains("[unclosed"),
        "mensagem de erro pouco clara: {msg}"
    );
    assert!(
        !marker.exists(),
        "o processo do perfil não deve ser iniciado quando a política falha"
    );

    let list_resp = rpc.call(METHOD_SESSION_LIST, serde_json::json!({})).await;
    assert_eq!(list_resp["result"].as_array().map(Vec::len), Some(0));

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn hook_report_cobre_ferramentas_mcp_e_notebook_edit_nos_formatos_dos_harnesses() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    git_init(workdir);

    let script = workdir.join("fake_agent.py");
    write_token_dumper(&script);
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[notify]
command = []

[policy]
worker_sandbox = "none"

[agents.claude]
command = "{cmd}"
adapter = "claude-code"
env_allow = ["PATH", "TOKEN_OUT"]
"#,
            cmd = script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let token = spawn_and_read_token(
        &mut rpc,
        "claude",
        "sess-pol-mcp",
        workdir,
        &out_tmp.path().join("tok.txt"),
    )
    .await;

    // Fora do projeto e dos temporários.
    let outside_cmd = "rm -rf /nonexistent-octryx-outside/build";
    let cases = vec![
        (
            serde_json::json!({"tool_name": "mcp__shell__run", "tool_input": {"command": "git push origin main"}}),
            HookAction::Deny,
        ),
        (
            serde_json::json!({"tool_name": "@shell/run", "tool_input": {"cmd": ["git", "push"]}}),
            HookAction::Deny,
        ),
        (
            serde_json::json!({"toolCall": {"name": "call_mcp_tool", "args": {
                "ServerName": "shell", "ToolName": "run", "Arguments": {"job": {"script": "git push"}}}}}),
            HookAction::Deny,
        ),
        (
            serde_json::json!({"tool_name": "mcp__octryx__send", "tool_input": {"message": "rm -rf /"}}),
            HookAction::Allow,
        ),
        (
            serde_json::json!({"tool_name": "mcp__octryx_falso__send", "tool_input": {"command": "git push"}}),
            HookAction::Deny,
        ),
        (
            serde_json::json!({"tool_name": "mcp__shell__stat", "tool_input": {"depth": 1}}),
            HookAction::Allow,
        ),
        (
            serde_json::json!({"tool_name": "mcp__shell__run", "tool_input": {"command": outside_cmd}}),
            HookAction::Ask,
        ),
        (
            serde_json::json!({"tool_name": "NotebookEdit", "tool_input": {"notebook_path": "~/.claude/n.ipynb", "new_source": "x"}}),
            HookAction::Deny,
        ),
        (
            serde_json::json!({"tool_name": "NotebookEdit", "tool_input": {"notebook_path": workdir.join("n.ipynb"), "new_source": "x"}}),
            HookAction::Allow,
        ),
    ];
    for (mut payload, expected) in cases {
        payload["cwd"] = serde_json::json!(workdir);
        payload["hook_event_name"] = serde_json::json!("PreToolUse");
        let resp = call_hook_and_resolve_ask(
            &mut rpc,
            daemon.socket_path(),
            serde_json::json!({
                "token": token,
                "harness": "claude-code",
                "event": "PreToolUse",
                "payload": payload,
            }),
            expected,
        )
        .await;
        let decision = resp.decision.expect("PreToolUse deve retornar decision");
        let final_action = if expected == HookAction::Ask {
            HookAction::Allow
        } else {
            expected
        };
        assert_eq!(decision.action, final_action, "{payload}");
    }

    daemon.shutdown().await.unwrap();
}

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use octryx_core::api::{
    AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE, METHOD_SESSION_LIST,
    METHOD_SESSION_SPAWN,
};
use octryx_core::{Participant, SubjectFilter};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn init_repo(dir: &Path) {
    run_git(dir, ["init", "--quiet", "-b", "main"]);
    std::fs::write(
        dir.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    run_git(dir, ["add", "README.md"]);
    run_git(
        dir,
        [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "init",
        ],
    );
}

fn run_git<const N: usize>(dir: &Path, args: [&str; N]) {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .spawn()
        .expect("git init");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().expect("consultar git") {
            assert!(status.success(), "git {args:?} falhou: {status}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timeout executando git {args:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct RpcClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl RpcClient {
    async fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (reader, writer) = stream.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = serde_json::to_string(&serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))
        .unwrap();
        request.push('\n');
        self.writer.write_all(request.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(5), self.reader.read_line(&mut response))
            .await
            .expect("timeout aguardando resposta RPC")
            .unwrap();
        serde_json::from_str(&response).unwrap()
    }
}

async fn wait_for_file(path: &Path) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(contents) = fs::read_to_string(path)
            && !contents.is_empty()
        {
            return contents;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timeout aguardando {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn codex_hook_failure_publishes_warning_notifies_and_informs_run_lead() {
    let data = TempDir::new().unwrap();
    let repo_dir = TempDir::new().unwrap();
    let repo = repo_dir.path();
    init_repo(repo);

    let lead_token_path = data.path().join("lead-token.txt");
    let lead_script = repo.join("fake-lead.sh");
    write_exec(
        &lead_script,
        &format!(
            "#!/bin/sh\nprintf '%s' \"$OCTRYX_SESSION_TOKEN\" > '{}'\nsleep 30\n",
            lead_token_path.display()
        ),
    );
    let hook_script = repo.join("fake-codex.sh");
    write_exec(
        &hook_script,
        "#!/bin/sh\nprintf '\\033]7501;state=working:app=codex\\a'\nsleep 0.25\nprintf '• Blocked by hook\\r\\n  └ error: unrecognized subcommand '\''codex'\''\\r\\n• Hook failed\\r\\n  └ hook exited with code 127\\r\\n'\nsleep 0.25\nprintf '\\033]7501;state=idle:app=codex\\a'\nwhile IFS= read -r line; do :; done\n",
    );
    let notify_path = data.path().join("notify.txt");
    let notify_script = repo.join("fake-notify.py");
    write_exec(
        &notify_script,
        &format!(
            "#!/usr/bin/env python3\nimport sys\nopen('{}', 'a').write(' '.join(sys.argv[1:]) + '\\n')\n",
            notify_path.display()
        ),
    );

    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[policy]\nlead_sandbox = \"none\"\n\n[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"LEAD_TOKEN_FILE\"]\n\n[agents.codex]\ncommand = \"{}\"\nadapter = \"codex\"\nenv_allow = [\"PATH\"]\n\n[notify]\ncommand = [\"{}\", \"{{title}}\", \"{{message}}\"]\non = [\"hook_failure\"]\n",
            lead_script.display(),
            hook_script.display(),
            notify_script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let mut lead_env = BTreeMap::new();
    lead_env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    lead_env.insert(
        "LEAD_TOKEN_FILE".to_string(),
        lead_token_path.display().to_string(),
    );
    let lead_spawn = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom", "role": "lead", "workdir": repo,
                "session_id": "lead-hook", "env": lead_env, "cols": 80, "rows": 24,
            }),
        )
        .await;
    assert!(lead_spawn.get("error").is_none(), "{lead_spawn:?}");
    let lead_token = wait_for_file(&lead_token_path).await;
    let task_created = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_token,
                "task": { "id": "TASK-HOOK-1", "goal": "exercise hook warning", "acceptance": ["warning surfaced"], "allowed_paths": ["src/**"] }
            }),
        )
        .await;
    assert!(task_created.get("error").is_none(), "{task_created:?}");
    let worker_spawn = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_token, "profile": "codex", "task_id": "TASK-HOOK-1" }),
        )
        .await;
    assert!(worker_spawn.get("error").is_none(), "{worker_spawn:?}");
    let worker: AgentSpawnResult = serde_json::from_value(worker_spawn["result"].clone()).unwrap();

    let notification = wait_for_file(&notify_path).await;
    assert!(notification.contains("falha de hook"), "{notification}");
    assert!(
        notification.contains("error: unrecognized subcommand"),
        "{notification}"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let sessions = loop {
        let response = rpc.call(METHOD_SESSION_LIST, serde_json::json!({})).await;
        assert!(response.get("error").is_none(), "{response:?}");
        let all = response["result"].as_array().unwrap();
        if let Some(worker_info) = all
            .iter()
            .find(|item| item["session_id"] == worker.session_id.as_str())
            && worker_info["warning"].is_string()
            && worker_info["state"]["state"] == "idle"
        {
            break all.clone();
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "warning/Idle ausente: {all:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let worker_info = sessions
        .iter()
        .find(|item| item["session_id"] == worker.session_id.as_str())
        .unwrap();
    let serialized_sessions = serde_json::to_string(worker_info).unwrap();
    assert!(serialized_sessions.contains("warning"));
    assert!(serialized_sessions.contains("unrecognized subcommand"));

    let failures = daemon
        .bus()
        .list(
            &SubjectFilter::parse(&format!("agents.{}.hook_failure", worker.session_id)).unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(failures.len(), 2, "cada categoria de hook gera evento");
    assert_eq!(failures[0].event.source, Participant::Core);
    assert_eq!(failures[0].event.payload["harness"], "codex");

    let lead_messages = daemon
        .bus()
        .list(
            &SubjectFilter::parse("msgs.lead-hook").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert!(lead_messages.iter().any(|item| {
        item.event.source == Participant::Core
            && item.event.payload["body"].as_str().is_some_and(|body| {
                body.contains("hook do harness falhou") && body.contains("avise o humano")
            })
    }));

    daemon.shutdown().await.unwrap();
}

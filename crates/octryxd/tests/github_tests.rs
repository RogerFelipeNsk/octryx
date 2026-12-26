//! O cliente falso só propõe uma tag. A decisão humana é sempre negativa.
//! Não há leitura do GitHub nem uso de credenciais de uma conta real.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::api::{
    ERR_FORBIDDEN, METHOD_AGENT_GITHUB, METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST,
    METHOD_GITHUB_ENABLE, METHOD_SESSION_SPAWN,
};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

async fn rpc(socket: &Path, method: &str, params: Value) -> Value {
    let mut stream = UnixStream::connect(socket).await.unwrap();
    let request = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    BufReader::new(stream)
        .read_line(&mut response)
        .await
        .unwrap();
    serde_json::from_str(&response).unwrap()
}

async fn spawn(socket: &Path, dir: &Path, role: &str) -> String {
    let path = dir.join(format!("{role}.tok"));
    let result = rpc(
        socket,
        METHOD_SESSION_SPAWN,
        json!({
            "profile":"custom", "role":role, "session_id":role, "workdir":dir,
            "env":{"TOKEN_FILE":path,"PATH":std::env::var("PATH").unwrap()},
            "cols":80,"rows":24,
        }),
    )
    .await;
    assert!(result.get("error").is_none(), "spawn {role}: {result}");
    for _ in 0..250 {
        if let Ok(token) = fs::read_to_string(&path)
            && !token.trim().is_empty()
        {
            return token.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("cliente {role} não iniciou");
}

#[tokio::test]
async fn only_enabled_lead_can_request_a_tag_and_human_may_deny_it() {
    let data = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    let dir = work.path();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/repo.git",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(dir)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()
                .unwrap()
                .success()
        );
    }
    let script = dir.join("fake.sh");
    fs::write(
        &script,
        "#!/bin/sh\nprintenv OCTRYX_SESSION_TOKEN > \"$TOKEN_FILE\"\nexec sleep 30\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        dir.join("octryx.toml"),
        format!(
            r#"
[notify]
command = []
[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOKEN_FILE"]
"#,
            script.display()
        ),
    )
    .unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: data.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let socket = daemon.socket_path();
    let lead = spawn(socket, dir, "lead").await;
    let worker = spawn(socket, dir, "worker").await;
    let tag =
        |token: &str| json!({"token":token,"action":"tag","tag":"v1.2.3","target":"a".repeat(40)});
    let enable = |id: &str, repo: &str| json!({"session_id":id,"repo":repo});
    let before = rpc(socket, METHOD_AGENT_GITHUB, tag(&lead)).await;
    assert_eq!(before["error"]["code"], ERR_FORBIDDEN);
    let denied = rpc(
        socket,
        METHOD_GITHUB_ENABLE,
        enable("worker", "example/repo"),
    )
    .await;
    assert_eq!(denied["error"]["code"], ERR_FORBIDDEN);
    let mismatch = rpc(
        socket,
        METHOD_GITHUB_ENABLE,
        enable("lead", "example/outro"),
    )
    .await;
    assert!(mismatch.get("error").is_some());
    let mut forged_enable = enable("lead", "example/repo");
    forged_enable["token"] = json!(lead);
    assert_eq!(
        rpc(socket, METHOD_GITHUB_ENABLE, forged_enable).await["error"]["code"],
        -32602
    );
    let ok = rpc(socket, METHOD_GITHUB_ENABLE, enable("lead", "example/repo")).await;
    assert!(ok.get("error").is_none(), "{ok}");
    let rejected = rpc(socket, METHOD_AGENT_GITHUB, tag(&worker)).await;
    assert_eq!(rejected["error"]["code"], ERR_FORBIDDEN);
    let mut forged = tag(&lead);
    forged["repo"] = json!("different/repo");
    assert_eq!(
        rpc(socket, METHOD_AGENT_GITHUB, forged).await["error"]["code"],
        -32602
    );
    let requested = rpc(socket, METHOD_AGENT_GITHUB, tag(&lead)).await;
    let id = requested["result"]["approval_id"]
        .as_str()
        .expect("aprovação pendente");
    let duplicate = rpc(socket, METHOD_AGENT_GITHUB, tag(&lead)).await;
    assert!(duplicate.get("error").is_some());
    let pending = rpc(socket, METHOD_APPROVAL_LIST, json!({})).await;
    assert_eq!(pending["result"]["pending"].as_array().unwrap().len(), 1);
    assert_eq!(pending["result"]["pending"][0]["approval_id"], id);
    let item = &pending["result"]["pending"][0];
    assert_eq!(item["tool"], "octryx:github");
    assert_eq!(item["targets"], json!(["example/repo"]));
    assert!(item["command"].as_str().unwrap().contains("v1.2.3"));
    assert!(!pending.to_string().contains(&lead));
    let denied = rpc(
        socket,
        METHOD_APPROVAL_DECIDE,
        json!({"approval_id":id,"approve":false}),
    )
    .await;
    assert!(denied.get("error").is_none(), "{denied}");
    let off = rpc(socket, METHOD_GITHUB_ENABLE, enable("lead", "off")).await;
    assert!(off.get("error").is_none(), "{off}");
    assert_eq!(
        rpc(socket, METHOD_AGENT_GITHUB, tag(&lead)).await["error"]["code"],
        ERR_FORBIDDEN
    );
    assert_eq!(
        rpc(socket, METHOD_APPROVAL_LIST, json!({})).await["result"]["pending"],
        json!([])
    );
    daemon.shutdown().await.unwrap();
}

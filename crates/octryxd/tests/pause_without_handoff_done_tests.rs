//! Pausa de um agente que imita o Codex: grava `.octryx/handoff.md`, volta ao prompt e **não**
//! chama `handoff_done` (EXEC-010, M2). A pausa tem de terminar bem antes do `grace_seconds`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use octryx_core::api::{
    METHOD_HOOK_REPORT, METHOD_RUN_GET, METHOD_RUN_PAUSE, METHOD_SESSION_LIST, PauseReason,
    RunInfo, RunStatus,
};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;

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

async fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .await
        .expect("falha ao executar git");
    assert!(
        out.status.success(),
        "git {:?} falhou em {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

async fn init_git_repo_with_commit(dir: &Path, toml_contents: &str) {
    git_in(dir, &["init", "--quiet", "-b", "main"]).await;
    git_in(dir, &["config", "user.name", "Octryx Test"]).await;
    git_in(dir, &["config", "user.email", "octryx@example.com"]).await;
    fs::write(dir.join("README.md"), "repo inicial\n").unwrap();
    fs::write(dir.join("octryx.toml"), toml_contents).unwrap();
    git_in(dir, &["add", "README.md", "octryx.toml"]).await;
    git_in(dir, &["commit", "--quiet", "-m", "initial"]).await;
}

async fn wait_for_file(path: &Path) -> String {
    for _ in 0..250 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi gravado a tempo", path.display());
}

async fn wait_run_paused(rpc: &mut RpcClient, run_id: &str) -> RunInfo {
    for _ in 0..250 {
        let resp = rpc
            .call(METHOD_RUN_GET, serde_json::json!({ "run_id": run_id }))
            .await;
        if let Some(res) = resp.get("result") {
            let info: RunInfo = serde_json::from_value(res.clone()).unwrap();
            if info.status == RunStatus::Paused {
                return info;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("run {run_id} não chegou a PAUSED");
}

/// Fake do Codex. `FAKE_MODE`:
/// - `osc`: working -> grava o handoff -> idle, tudo por OSC 7501 (sem hook);
/// - `notify_busy`: working por OSC, grava o handoff e espera o `notify` (enviado pelo teste);
/// - `notify_idle`: nunca fica `busy` (sem OSC), grava o handoff e espera o `notify`;
/// - `ignore`: trabalha após a instrução e volta a idle sem handoff.
fn write_fake_codex(path: &Path) {
    fs::write(
        path,
        r##"#!/usr/bin/env python3
import os, sys, time

mode = os.environ["FAKE_MODE"]

def osc(state):
    sys.stdout.write("\x1b]7501;state=%s\x07" % state)
    sys.stdout.flush()

with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))

osc("idle")
sys.stdout.write("> ")
sys.stdout.flush()

if mode in ("long_accept", "queued", "generic_late"):
    while not os.path.exists(os.environ["START_TURN"]):
        time.sleep(0.02)
    with open(os.environ["TURN_OUT"], "w") as f:
        f.write("busy")
    if mode == "generic_late":
        sys.stdout.write("processing long task\n")
        sys.stdout.flush()
        time.sleep(1.2)
        sys.stdout.write("> ")
        sys.stdout.flush()
    else:
        osc("working")
    if mode == "queued":
        time.sleep(1.0)
        osc("idle")
        sys.stdout.write("> ")
        sys.stdout.flush()
        time.sleep(1.0)
        osc("working")

for line in sys.stdin:
    if "[octryx]" not in line:
        continue
    with open(os.environ["INPUT_OUT"], "w") as f:
        f.write(line)
    if mode == "queued" and not os.path.exists(os.path.join(os.environ["TOK_OUT"] + ".queued")):
        open(os.environ["TOK_OUT"] + ".queued", "w").close()
        os.makedirs(".octryx", exist_ok=True)
        with open(".octryx/handoff.md", "w") as hf:
            hf.write("# Handoff\nQueued delivery.\n")
        osc("idle")
        sys.stdout.write("> ")
        sys.stdout.flush()
        continue
    if mode != "notify_idle":
        osc("working")
    if mode == "generic_late":
        sys.stdout.write("processing handoff\n")
        sys.stdout.flush()
    time.sleep(0.3)
    if mode == "ignore":
        osc("idle")
        sys.stdout.write("> ")
        sys.stdout.flush()
        continue
    os.makedirs(".octryx", exist_ok=True)
    with open(".octryx/handoff.md", "w") as hf:
        hf.write("# Handoff\nSem chamar handoff_done.\n")
    if mode == "generic_late":
        sys.stdout.write("> ")
        sys.stdout.flush()
    if mode in ("osc", "long_accept"):
        osc("idle")
        sys.stdout.write("> ")
        sys.stdout.flush()
"##,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

async fn wait_lead_idle(rpc: &mut RpcClient) {
    for _ in 0..250 {
        let resp = rpc
            .call(
                METHOD_SESSION_LIST,
                serde_json::json!({ "include_exited": false }),
            )
            .await;
        if let Some(list) = resp["result"].as_array()
            && list.iter().any(|s| s["state"]["state"] == "idle")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("lead não chegou a idle");
}

async fn wait_lead_busy(rpc: &mut RpcClient) {
    for _ in 0..250 {
        let resp = rpc
            .call(
                METHOD_SESSION_LIST,
                serde_json::json!({ "include_exited": false }),
            )
            .await;
        if let Some(list) = resp["result"].as_array()
            && list.iter().any(|s| s["state"]["state"] == "busy")
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("lead não chegou a busy");
}

async fn pause_without_handoff_done(mode: &str) {
    tokio::time::timeout(Duration::from_secs(40), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();
        let script = repo.join("fake_codex.py");
        write_fake_codex(&script);
        let toml = format!(
            r#"[policy]
lead_sandbox = "none"

[notify]
command = []

[pause]
grace_seconds = 30

[agents.codex_fake]
command = "{}"
adapter = "{adapter}"
env_allow = ["PATH", "FAKE_MODE", "TOK_OUT", "INPUT_OUT", "TURN_OUT", "START_TURN"]
"#,
            script.display(),
            adapter = if mode == "generic_late" {
                "pty-generic"
            } else {
                "codex"
            }
        );
        init_git_repo_with_commit(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let tok_file = data_dir.path().join("lead.tok");
        let input_file = data_dir.path().join("input.txt");
        let turn_file = data_dir.path().join("turn.txt");
        let start_turn = data_dir.path().join("start-turn");
        let spawn = rpc
            .call(
                octryx_core::api::METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "codex_fake",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-np",
                    "env": {
                        "PATH": std::env::var("PATH").unwrap_or_default(),
                        "FAKE_MODE": mode,
                        "TOK_OUT": tok_file.display().to_string(),
                        "INPUT_OUT": input_file.display().to_string(),
                        "TURN_OUT": turn_file.display().to_string(),
                        "START_TURN": start_turn.display().to_string(),
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn.get("error").is_none(), "spawn: {spawn:?}");
        let tok = wait_for_file(&tok_file).await;
        wait_lead_idle(&mut rpc).await;
        if mode == "long_accept" || mode == "queued" || mode == "generic_late" {
            fs::write(&start_turn, "start").unwrap();
            wait_for_file(&turn_file).await;
            wait_lead_busy(&mut rpc).await;
        }

        let started = Instant::now();
        let pause = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "token": tok, "reason": "user_pause" }),
            )
            .await;
        assert!(pause.get("error").is_none(), "run.pause: {pause:?}");
        if mode == "long_accept" {
            let instruction = wait_for_file(&input_file).await;
            assert!(
                instruction.contains("Pausa da run solicitada"),
                "{instruction:?}"
            );
        }
        if mode == "generic_late" {
            tokio::time::sleep(Duration::from_millis(250)).await;
            assert!(
                !input_file.exists(),
                "instrução foi colada enquanto pty-generic estava ocupado"
            );
        }

        if mode == "ignore" {
            let instruction = wait_for_file(&input_file).await;
            assert!(
                instruction.contains("Pausa da run solicitada"),
                "{instruction:?}"
            );
        }
        if mode == "queued" {
            let instruction = wait_for_file(&input_file).await;
            assert!(
                instruction.contains("Pausa da run solicitada"),
                "{instruction:?}"
            );
        }
        if mode == "generic_late" {
            let instruction = wait_for_file(&input_file).await;
            assert!(
                instruction.contains("Pausa da run solicitada"),
                "{instruction:?}"
            );
        }
        if mode.starts_with("notify") {
            // O Codex real avisa o fim do turno pelo `notify`; aqui o teste faz esse papel
            // depois que o agente gravou o arquivo.
            wait_for_file(&repo.join(".octryx/handoff.md")).await;
            let hook = rpc
                .call(
                    METHOD_HOOK_REPORT,
                    serde_json::json!({
                        "token": tok,
                        "harness": "codex",
                        "event": "notify",
                        "payload": {"type": "agent-turn-complete", "thread-id": "thr-1"},
                    }),
                )
                .await;
            assert!(hook.get("error").is_none(), "notify: {hook:?}");
        }

        let info = wait_run_paused(&mut rpc, "run-lead-np").await;
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "[{mode}] a pausa levou {elapsed:?}; devia terminar bem antes do grace de 30 s"
        );
        let manifest = info.manifest.expect("manifesto presente em PAUSED");
        assert_eq!(manifest.reason, PauseReason::UserPause);
        if mode == "ignore" {
            assert_eq!(
                manifest.lead.handoff, None,
                "[{mode}] handoff deveria ser null"
            );
        } else {
            assert_eq!(
                manifest.lead.handoff.as_deref(),
                Some(Path::new(".octryx/handoff.md")),
                "[{mode}] handoff deveria constar no manifesto"
            );
        }
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste excedeu o tempo");
}

#[tokio::test]
async fn pause_infers_handoff_from_osc_idle_without_handoff_done() {
    pause_without_handoff_done("osc").await;
}

#[tokio::test]
async fn pause_infers_handoff_from_codex_notify_while_busy() {
    pause_without_handoff_done("notify_busy").await;
}

#[tokio::test]
async fn pause_infers_handoff_from_codex_notify_when_state_never_left_idle() {
    pause_without_handoff_done("notify_idle").await;
}

#[tokio::test]
async fn pause_finishes_early_when_agent_ignores_the_instruction() {
    pause_without_handoff_done("ignore").await;
}

#[tokio::test]
async fn pause_instruction_is_delivered_during_a_long_turn() {
    pause_without_handoff_done("long_accept").await;
}

#[tokio::test]
async fn pause_queued_until_next_turn_is_not_mistaken_for_completion() {
    pause_without_handoff_done("queued").await;
}

#[tokio::test]
async fn pause_is_delivered_when_non_capable_adapter_becomes_idle() {
    pause_without_handoff_done("generic_late").await;
}

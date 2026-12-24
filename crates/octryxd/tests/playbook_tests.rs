//! Testes de integração do playbook congelado por run, `agent.playbook`, `policy show/apply` e retomada.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use octryx_core::api::{
    ERR_FORBIDDEN, METHOD_AGENT_PLAYBOOK, METHOD_AGENT_SPAWN, METHOD_RUN_PAUSE, METHOD_RUN_RESUME,
    METHOD_SESSION_SPAWN, PauseReason, PlaybookResult, RunStatus,
};
use octryx_core::config::{PLAYBOOK_FILE, PLAYBOOK_MAX_BYTES};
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
        let mut resp = String::new();
        self.reader.read_line(&mut resp).await.unwrap();
        serde_json::from_str(&resp).unwrap()
    }
}

fn write_fake_agent(dir: &Path) -> PathBuf {
    let script = dir.join("fake_agent.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import os, time
# O worker herda TOK_OUT do lead e a retomada reabre os dois: cada um no seu arquivo.
out = os.environ["TOK_OUT"]
if "/worktrees/" in os.getcwd():
    out += ".worker"
with open(out, "w") as f:
    f.write(os.environ["OCTRYX_SESSION_TOKEN"])
while True:
    time.sleep(0.1)
"#,
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

async fn wait_for_token(path: &Path) -> String {
    for _ in 0..250 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("token não gravado em {}", path.display());
}

async fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} falhou: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn base_config(script: &Path, extra_profile: bool) -> String {
    let extra = if extra_profile {
        format!(
            "\n[agents.worker_fake]\ncommand = \"{}\"\nadapter = \"claude-code\"\nmodel = \"m-inicial\"\neffort = \"high\"\nenv_allow = [\"HOME\", \"PATH\", \"TERM\", \"LANG\", \"TMPDIR\", \"TOK_OUT\"]\n",
            script.display()
        )
    } else {
        String::new()
    };
    format!(
        "[run]\nmax_concurrent = 2\n[pause]\ngrace_seconds = 1\n[policy]\nworker_sandbox = \"none\"\n[notify]\ncommand = []\n\n[agents.lead_fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"HOME\", \"PATH\", \"TERM\", \"LANG\", \"TMPDIR\", \"TOK_OUT\"]\n{extra}",
        script.display()
    )
}

async fn init_repo(dir: &Path, toml_content: &str, playbook: Option<&[u8]>) {
    git_in(dir, &["init", "--quiet", "-b", "main"]).await;
    git_in(dir, &["config", "user.name", "Octryx Test"]).await;
    git_in(dir, &["config", "user.email", "octryx@example.com"]).await;
    fs::write(dir.join("octryx.toml"), toml_content).unwrap();
    git_in(dir, &["add", "octryx.toml"]).await;
    if let Some(bytes) = playbook {
        fs::write(dir.join(PLAYBOOK_FILE), bytes).unwrap();
        git_in(dir, &["add", PLAYBOOK_FILE]).await;
    }
    git_in(dir, &["commit", "--quiet", "-m", "initial"]).await;
}

#[tokio::test]
async fn playbook_lifecycle_policy_apply_resume_and_worker_refused() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();
        let script = write_fake_agent(out_tmp.path());
        let tok_out = out_tmp.path().join("tok");
        let toml = format!(
            "{}\n[roles.worker]\nprofile = 'worker_fake'\n",
            base_config(&script, true)
        );
        init_repo(repo, &toml, Some(b"# Playbook v1\nsegredo-v1\n")).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let path_env = std::env::var("PATH").unwrap_or_default();

        let spawn_lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead_fake",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-pb1",
                    "env": {
                        "PATH": path_env,
                        "TOK_OUT": tok_out.display().to_string(),
                    },
                    "cols": 120,
                    "rows": 40,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
        let lead_tok = wait_for_token(&tok_out).await;

        // Snapshot criado com 0600.
        let snap_path = data_dir.path().join("runs/run-lead-pb1/playbook.md");
        assert!(snap_path.exists());
        assert_eq!(
            fs::metadata(&snap_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Lead recebe conteúdo e perfis congelados.
        let pb_resp = rpc
            .call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": lead_tok }),
            )
            .await;
        assert!(pb_resp.get("error").is_none(), "{pb_resp:?}");
        let pb: PlaybookResult = serde_json::from_value(pb_resp["result"].clone()).unwrap();
        assert_eq!(pb.source, "project");
        assert_eq!(pb.default_worker.as_deref(), Some("worker_fake"));
        assert_eq!(pb.content, "# Playbook v1\nsegredo-v1\n");
        assert!(pb.warning.is_none(), "{pb:?}");
        let wf = pb
            .profiles
            .iter()
            .find(|p| p.name == "worker_fake")
            .expect("worker_fake nos perfis");
        assert_eq!(wf.model.as_deref(), Some("m-inicial"));
        assert_eq!(wf.effort.as_deref(), Some("high"));

        // Alterar a preferência local não muda o worker padrão da run em andamento.
        fs::write(
            repo.join("octryx.toml"),
            toml.replace("'worker_fake'", "'ausente'"),
        )
        .unwrap();
        // Sobe worker esvaziando TOK_OUT antes.
        fs::write(&tok_out, "").unwrap();
        let ws = rpc
            .call(METHOD_AGENT_SPAWN, serde_json::json!({ "token": lead_tok }))
            .await;
        assert!(ws.get("error").is_none(), "{ws:?}");
        let worker_tok = wait_for_token(&out_tmp.path().join("tok.worker")).await;

        // Worker é recusado em get_playbook.
        let denied = rpc
            .call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": worker_tok }),
            )
            .await;
        assert_eq!(denied["error"]["code"], ERR_FORBIDDEN, "{denied:?}");

        // Altera playbook e modelo no projeto no meio da run.
        fs::write(repo.join(PLAYBOOK_FILE), "# Playbook v2\nsegredo-v2\n").unwrap();
        fs::write(
            repo.join("octryx.toml"),
            toml.replace("m-inicial", "m-novo"),
        )
        .unwrap();

        let pb_mid: PlaybookResult = serde_json::from_value(
            rpc.call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": lead_tok }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(pb_mid.content, "# Playbook v1\nsegredo-v1\n");
        assert!(
            pb_mid
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("versão anterior")),
            "{pb_mid:?}"
        );
        assert_eq!(
            pb_mid
                .profiles
                .iter()
                .find(|p| p.name == "worker_fake")
                .unwrap()
                .model
                .as_deref(),
            Some("m-inicial")
        );

        // policy.show mostra "alterado" sem o conteúdo.
        let show = rpc
            .call(
                "policy.show",
                serde_json::json!({ "run_id": "run-lead-pb1" }),
            )
            .await;
        let show_str = serde_json::to_string(&show).unwrap();
        assert!(!show_str.contains("segredo-v1"), "{show_str}");
        assert!(!show_str.contains("segredo-v2"), "{show_str}");
        let pb_diff = show["result"]["diferencas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["chave"] == "playbook")
            .expect("diff do playbook presente");
        assert_eq!(pb_diff["depois"], "alterado");

        // policy.apply como humano atualiza cópia com 0600.
        let applied = rpc
            .call(
                "policy.apply",
                serde_json::json!({
                    "run_id": "run-lead-pb1",
                    "diferencas_esperadas": show["result"]["diferencas"]
                }),
            )
            .await;
        assert_eq!(applied["result"]["aplicado"], true, "{applied:?}");
        assert_eq!(
            fs::metadata(&snap_path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let pb_after: PlaybookResult = serde_json::from_value(
            rpc.call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": lead_tok }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(pb_after.content, "# Playbook v2\nsegredo-v2\n");
        assert!(pb_after.warning.is_none(), "{pb_after:?}");

        // Pausa, altera playbook para v3 e retoma: deve manter v2 com aviso.
        let paused = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-lead-pb1", "reason": PauseReason::UserPause }),
            )
            .await;
        assert!(paused.get("error").is_none(), "{paused:?}");
        let paused_status = serde_json::to_value(RunStatus::Paused).unwrap();
        let mut is_paused = false;
        for _ in 0..100 {
            let get = rpc
                .call("run.get", serde_json::json!({ "run_id": "run-lead-pb1" }))
                .await;
            if get["result"]["status"] == paused_status {
                is_paused = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(is_paused, "run não entrou em Paused");
        fs::write(repo.join(PLAYBOOK_FILE), "# Playbook v3\n").unwrap();
        fs::write(&tok_out, "").unwrap();
        let resumed = rpc
            .call(
                METHOD_RUN_RESUME,
                serde_json::json!({
                    "run_id": "run-lead-pb1",
                    "lead_profile": "lead_fake",
                    "env": {
                        "PATH": path_env,
                        "TOK_OUT": tok_out.display().to_string(),
                    },
                    "cols": 120,
                    "rows": 40,
                }),
            )
            .await;
        assert!(resumed.get("error").is_none(), "{resumed:?}");
        let new_lead_tok = wait_for_token(&tok_out).await;
        let resp = rpc
            .call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": new_lead_tok }),
            )
            .await;
        let pb_resumed: PlaybookResult = serde_json::from_value(resp["result"].clone())
            .unwrap_or_else(|err| panic!("{err}: {resp}"));
        assert_eq!(pb_resumed.content, "# Playbook v2\nsegredo-v2\n");
        assert!(
            pb_resumed
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("versão anterior")),
            "{pb_resumed:?}"
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn run_without_playbook_and_oversized_playbook_open_cleanly() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let repo_sem = TempDir::new().unwrap();
        let repo_big = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let script = write_fake_agent(out_tmp.path());
        let tok_out = out_tmp.path().join("tok");
        let toml = base_config(&script, false);

        init_repo(repo_sem.path(), &toml, None).await;
        let big = vec![b'x'; PLAYBOOK_MAX_BYTES + 10];
        init_repo(repo_big.path(), &toml, Some(&big)).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let path_env = std::env::var("PATH").unwrap_or_default();

        // 1. Run sem playbook.
        let spawn_sem = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead_fake",
                    "role": "lead",
                    "workdir": repo_sem.path(),
                    "session_id": "lead-sem",
                    "env": {
                        "PATH": path_env,
                        "TOK_OUT": tok_out.display().to_string(),
                    },
                    "cols": 120,
                    "rows": 40,
                }),
            )
            .await;
        assert!(spawn_sem.get("error").is_none(), "{spawn_sem:?}");
        let tok_sem = wait_for_token(&tok_out).await;
        let absent_path = data_dir.path().join("runs/run-lead-sem/playbook.absent");
        assert!(absent_path.exists());
        assert_eq!(
            fs::metadata(&absent_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let pb_sem: PlaybookResult = serde_json::from_value(
            rpc.call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": tok_sem }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(pb_sem.source, "none");
        assert!(pb_sem.content.is_empty());
        assert!(pb_sem.warning.is_none());

        // Criar playbook depois não entra na run.
        fs::write(repo_sem.path().join(PLAYBOOK_FILE), "# tardio\n").unwrap();
        let pb_tardio: PlaybookResult = serde_json::from_value(
            rpc.call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": tok_sem }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(pb_tardio.source, "none");
        assert!(pb_tardio.content.is_empty());
        assert!(
            pb_tardio
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("sem playbook"))
        );

        let show = rpc
            .call(
                "policy.show",
                serde_json::json!({ "run_id": "run-lead-sem" }),
            )
            .await;
        let pb_diff = show["result"]["diferencas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["chave"] == "playbook")
            .unwrap();
        assert_eq!(pb_diff["depois"], "criado");
        assert!(!serde_json::to_string(&show).unwrap().contains("tardio"));

        // 2. Run antiga sem registro grava na primeira leitura.
        fs::remove_file(&absent_path).unwrap();
        let pb_old: PlaybookResult = serde_json::from_value(
            rpc.call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": tok_sem }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(pb_old.source, "project");
        assert_eq!(pb_old.content, "# tardio\n");
        let md_path = data_dir.path().join("runs/run-lead-sem/playbook.md");
        assert!(md_path.exists());
        assert_eq!(
            fs::metadata(&md_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // 3. Run com playbook > 32 KiB abre normalmente, sem playbook e com aviso.
        fs::write(&tok_out, "").unwrap();
        let spawn_big = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead_fake",
                    "role": "lead",
                    "workdir": repo_big.path(),
                    "session_id": "lead-big",
                    "env": {
                        "PATH": path_env,
                        "TOK_OUT": tok_out.display().to_string(),
                    },
                    "cols": 120,
                    "rows": 40,
                }),
            )
            .await;
        assert!(spawn_big.get("error").is_none(), "{spawn_big:?}");
        let tok_big = wait_for_token(&tok_out).await;
        let pb_big: PlaybookResult = serde_json::from_value(
            rpc.call(
                METHOD_AGENT_PLAYBOOK,
                serde_json::json!({ "token": tok_big }),
            )
            .await["result"]
                .clone(),
        )
        .unwrap();
        assert_eq!(pb_big.source, "none");
        assert!(pb_big.content.is_empty());
        assert!(
            pb_big
                .warning
                .as_deref()
                .is_some_and(|w| w.contains("32 KiB")),
            "{pb_big:?}"
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

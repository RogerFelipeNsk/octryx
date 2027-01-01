use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use octryx_core::api::{
    AgentSpawnResult, CheckpointManifest, ENV_ALLOWED_REF, METHOD_AGENT_SPAWN,
    METHOD_AGENT_TASK_CREATE, METHOD_RUN_GET, METHOD_RUN_PAUSE, METHOD_SESSION_KILL,
    METHOD_SESSION_SPAWN, RunInfo, RunStatus,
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

async fn run_git(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove(ENV_ALLOWED_REF)
        .env("GIT_AUTHOR_NAME", "Octryx Test")
        .env("GIT_AUTHOR_EMAIL", "octryx@example.com")
        .env("GIT_COMMITTER_NAME", "Octryx Test")
        .env("GIT_COMMITTER_EMAIL", "octryx@example.com")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .expect("git timeout")
        .expect("exec git")
}

async fn init_repo_on_base_branch(repo: &Path, toml: &str) {
    let out = run_git(repo, &["init", "--quiet", "-b", "main"], &[]).await;
    assert!(out.status.success(), "{:?}", out);
    fs::write(repo.join("octryx.toml"), toml).unwrap();
    fs::write(
        repo.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    let out = run_git(repo, &["add", "octryx.toml", "README.md"], &[]).await;
    assert!(out.status.success());
    let out = run_git(repo, &["commit", "--quiet", "-m", "init"], &[]).await;
    assert!(out.status.success());
    // Muda o repo principal para `base` para que `main` não fique checked-out e possamos
    // testar `git branch -f main HEAD` diretamente contra o hook `reference-transaction`.
    let out = run_git(repo, &["checkout", "--quiet", "-b", "base"], &[]).await;
    assert!(out.status.success());
}

fn write_fake_agent(path: &Path) {
    fs::write(
        path,
        r#"#!/usr/bin/env python3
import os, sys, time
out_env = os.environ["ENV_DUMP"]
with open(out_env, "w") as f:
    f.write(
        os.environ.get("OCTRYX_SESSION_TOKEN", "")
        + "\n"
        + os.environ.get("OCTRYX_ALLOWED_REF", "")
    )
sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

async fn wait_env_dump(path: &Path) -> (String, String) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(path)
            && !raw.trim().is_empty()
        {
            let mut lines = raw.lines();
            let tok = lines.next().unwrap_or("").trim().to_string();
            let allowed = lines.next().unwrap_or("").trim().to_string();
            if !tok.is_empty() {
                return (tok, allowed);
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timeout aguardando {}", path.display());
}

#[tokio::test]
async fn git_guard_blocks_other_refs_allows_own_branch_and_human_and_pause_checkpoint() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let agent_script = repo.join("fake_agent.py");
        write_fake_agent(&agent_script);
        let toml = format!(
            r#"[notify]
command = []

[pause]
grace_seconds = 1

[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "ENV_DUMP"]
"#,
            agent_script.display()
        );
        init_repo_on_base_branch(repo, &toml).await;

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let out_tmp = TempDir::new().unwrap();
        let lead_dump = out_tmp.path().join("lead.env");
        let path_env = std::env::var("PATH").unwrap_or_default();
        let spawn_lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "custom",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-gg",
                    "env": { "PATH": path_env, "ENV_DUMP": lead_dump.display().to_string() },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
        let (lead_tok, lead_allowed_ref) = wait_env_dump(&lead_dump).await;
        assert!(
            lead_allowed_ref.is_empty(),
            "lead fora de worktree gerenciado não deve receber OCTRYX_ALLOWED_REF: {lead_allowed_ref}"
        );

        let create_task = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_tok,
                    "task": {
                        "id": "T-GG-1",
                        "goal": "Testar guarda de git L4",
                        "acceptance": ["ok"],
                        "allowed_paths": ["src/**"],
                    }
                }),
            )
            .await;
        assert!(create_task.get("error").is_none(), "{create_task:?}");

        // Atualiza ENV_DUMP do worker escrevendo no mesmo dump file não precisa — mas worker herda ENV_DUMP do lead,
        // então verificamos antes de limpar ou gravamos depois que o lead já escreveu.
        fs::write(&lead_dump, "").unwrap();
        let spawn_w = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_tok,
                    "profile": "custom",
                    "task_id": "T-GG-1",
                }),
            )
            .await;
        assert!(spawn_w.get("error").is_none(), "{spawn_w:?}");
        let worker: AgentSpawnResult = serde_json::from_value(spawn_w["result"].clone()).unwrap();
        let (_worker_tok, worker_allowed_ref) = wait_env_dump(&lead_dump).await;
        let expected_ref = format!("refs/heads/{}", worker.branch);
        assert_eq!(worker_allowed_ref, expected_ref);

        let hook_path = repo.join(".git/hooks/reference-transaction");
        assert!(hook_path.is_file(), "hook reference-transaction deve estar instalado");

        // 1. Worker com OCTRYX_ALLOWED_REF consegue commitar na própria branch.
        fs::create_dir_all(worker.worktree.join("src")).unwrap();
        fs::write(worker.worktree.join("src/lib.rs"), "pub fn ok() -> i32 { 1 }\n").unwrap();
        let add_out = run_git(&worker.worktree, &["add", "src/lib.rs"], &[]).await;
        assert!(add_out.status.success());
        let commit_out = run_git(
            &worker.worktree,
            &["commit", "--quiet", "-m", "worker commit"],
            &[(ENV_ALLOWED_REF, &worker_allowed_ref)],
        )
        .await;
        assert!(
            commit_out.status.success(),
            "commit na própria branch deveria passar: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );

        // 2. Com OCTRYX_ALLOWED_REF, atualizar `main` falha.
        let main_before = run_git(repo, &["rev-parse", "refs/heads/main"], &[]).await;
        let main_sha_before = String::from_utf8_lossy(&main_before.stdout).trim().to_string();

        let branch_f_fail = run_git(
            &worker.worktree,
            &["branch", "-f", "main", "HEAD"],
            &[(ENV_ALLOWED_REF, &worker_allowed_ref)],
        )
        .await;
        assert!(
            !branch_f_fail.status.success(),
            "git branch -f main HEAD deveria falhar com OCTRYX_ALLOWED_REF"
        );

        let update_ref_fail = run_git(
            &worker.worktree,
            &["update-ref", "refs/heads/main", "HEAD"],
            &[(ENV_ALLOWED_REF, &worker_allowed_ref)],
        )
        .await;
        assert!(
            !update_ref_fail.status.success(),
            "git update-ref refs/heads/main HEAD deveria falhar com OCTRYX_ALLOWED_REF"
        );

        let main_after_fail = run_git(repo, &["rev-parse", "refs/heads/main"], &[]).await;
        assert_eq!(
            String::from_utf8_lossy(&main_after_fail.stdout).trim(),
            main_sha_before,
            "refs/heads/main não deve ter sido movido"
        );

        // 3. Sem OCTRYX_ALLOWED_REF (humano), ambas as atualizações passam mesmo com o hook instalado.
        let branch_f_ok = run_git(&worker.worktree, &["branch", "-f", "main", "HEAD"], &[]).await;
        assert!(
            branch_f_ok.status.success(),
            "sem variável, git branch -f main HEAD deve passar: {}",
            String::from_utf8_lossy(&branch_f_ok.stderr)
        );
        let update_ref_ok = run_git(
            repo,
            &["update-ref", "refs/heads/main", &main_sha_before],
            &[],
        )
        .await;
        assert!(
            update_ref_ok.status.success(),
            "sem variável, git update-ref deve passar: {}",
            String::from_utf8_lossy(&update_ref_ok.stderr)
        );

        // 4. Checkpoint da pausa continua funcionando e a limpeza remove o hook ao encerrar workers.
        let pause_resp = rpc
            .call(
                METHOD_RUN_PAUSE,
                serde_json::json!({ "run_id": "run-lead-gg", "reason": "user_pause" }),
            )
            .await;
        assert!(pause_resp.get("error").is_none(), "{pause_resp:?}");

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let paused_info = loop {
            let get_resp = rpc
                .call(METHOD_RUN_GET, serde_json::json!({ "run_id": "run-lead-gg" }))
                .await;
            let info: RunInfo = serde_json::from_value(get_resp["result"].clone()).unwrap();
            if info.status == RunStatus::Paused {
                break info;
            }
            assert!(tokio::time::Instant::now() < deadline, "timeout pause");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        let manifest: CheckpointManifest = paused_info.manifest.unwrap();
        assert!(manifest.sessions[0].checkpoint_ref.is_some());
        // O hook fica instalado (inerte sem OCTRYX_ALLOWED_REF): removê-lo abria uma corrida
        // com o git do humano em andamento.
        assert!(
            hook_path.exists(),
            "hook reference-transaction permanece instalado depois da pausa"
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste git_guard timeout");
}

#[tokio::test]
async fn git_guard_chains_existing_reference_transaction_hook_and_keeps_chain_after_cleanup() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        let agent_script = repo.join("fake_agent.py");
        write_fake_agent(&agent_script);
        let toml = format!(
            r#"[notify]
command = []

[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "ENV_DUMP"]
"#,
            agent_script.display()
        );
        init_repo_on_base_branch(repo, &toml).await;

        let out_tmp = TempDir::new().unwrap();
        let user_hook_log = out_tmp.path().join("user_reftx.log");
        let hook_path = repo.join(".git/hooks/reference-transaction");
        let original_hook = format!(
            "#!/bin/sh\necho \"USER:$1\" >> '{}'\ncat >> '{}'\nexit 0\n",
            user_hook_log.display(),
            user_hook_log.display()
        );
        fs::write(&hook_path, &original_hook).unwrap();
        fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        let dump_file = out_tmp.path().join("agent.env");
        let path_env = std::env::var("PATH").unwrap_or_default();
        rpc.call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-chain",
                "env": { "PATH": path_env, "ENV_DUMP": dump_file.display().to_string() },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
        let (lead_tok, _) = wait_env_dump(&dump_file).await;

        for tid in ["T-CH-1", "T-CH-2"] {
            rpc.call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_tok,
                    "task": {
                        "id": tid,
                        "goal": "Testar encadeamento",
                        "acceptance": ["ok"],
                        "allowed_paths": [format!("src/{tid}/**")],
                    }
                }),
            )
            .await;
        }

        fs::write(&dump_file, "").unwrap();
        let w1_resp = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-CH-1" }),
            )
            .await;
        let w1: AgentSpawnResult = serde_json::from_value(w1_resp["result"].clone()).unwrap();
        let (_, w1_ref) = wait_env_dump(&dump_file).await;

        fs::write(&dump_file, "").unwrap();
        let w2_resp = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-CH-2" }),
            )
            .await;
        let w2: AgentSpawnResult = serde_json::from_value(w2_resp["result"].clone()).unwrap();
        let (_, w2_ref) = wait_env_dump(&dump_file).await;

        assert!(
            repo.join(".git/hooks/reference-transaction.octryx-chained")
                .is_file()
        );

        // Hook existente recebe o stdin e roda, e guarda bloqueia refs/heads/main.
        let fail_out = run_git(
            &w1.worktree,
            &["update-ref", "refs/heads/main", "HEAD"],
            &[(ENV_ALLOWED_REF, &w1_ref)],
        )
        .await;
        assert!(!fail_out.status.success());
        let user_log = fs::read_to_string(&user_hook_log).unwrap();
        assert!(user_log.contains("USER:prepared"), "{user_log}");
        assert!(user_log.contains("refs/heads/main"), "{user_log}");

        // Matar apenas w1 mantém o hook ativo porque w2 ainda está vivo.
        rpc.call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": w1.session_id }),
        )
        .await;
        let fail_w2 = run_git(
            &w2.worktree,
            &["update-ref", "refs/heads/main", "HEAD"],
            &[(ENV_ALLOWED_REF, &w2_ref)],
        )
        .await;
        assert!(
            !fail_w2.status.success(),
            "hook deve continuar ativo enquanto w2 estiver vivo"
        );

        // Matar w2 (último worker): o hook do Octryx fica instalado e inerte, e o hook do
        // usuário continua encadeado e executado no git do humano (sem OCTRYX_ALLOWED_REF).
        rpc.call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": w2.session_id }),
        )
        .await;
        assert!(
            repo.join(".git/hooks/reference-transaction.octryx-chained")
                .exists()
        );
        fs::write(&user_hook_log, "").unwrap();
        let human = run_git(repo, &["update-ref", "refs/heads/human-ok", "HEAD"], &[]).await;
        assert!(
            human.status.success(),
            "{}",
            String::from_utf8_lossy(&human.stderr)
        );
        let user_log = fs::read_to_string(&user_hook_log).unwrap();
        assert!(user_log.contains("refs/heads/human-ok"), "{user_log}");

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste git_guard_chains timeout");
}

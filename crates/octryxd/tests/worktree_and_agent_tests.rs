use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use octryx_adapters::{
    Adapter, AdapterError, PlannedFile, SessionSpec, SpawnPlan, StateDetector, TrustEntry,
};
use octryx_bus::{EventBus, SqliteBus, SystemClock};
use octryx_core::api::{
    AgentSpawnResult, AgentStatusResult, ERR_FORBIDDEN, InboxReadResult, METHOD_AGENT_SPAWN,
    METHOD_AGENT_STATUS, METHOD_AGENT_TASK_CREATE, METHOD_AGENT_WHOAMI, METHOD_INBOX_READ,
    METHOD_MSG_SEND, METHOD_RUN_LIST, METHOD_SESSION_KILL, METHOD_SESSION_SPAWN,
    METHOD_TASK_RESUME, SessionSpawnParams, TaskGuardrailPayload, WhoAmIResult,
};
use octryx_core::{
    Limits, OscSequence, Participant, ScreenView, SessionId, SessionRole, SessionState,
    StartupDialog, StateChange, SubjectFilter, Task, TaskId, TaskStatus,
};
use octryxd::{CoreService, DaemonConfig, SessionService, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("falha ao rodar git");
    assert!(
        out.status.success(),
        "git {:?} falhou em {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo_with_commit(dir: &Path) {
    git_in(dir, &["init", "--quiet", "-b", "main"]);
    git_in(dir, &["config", "user.name", "Octryx Test"]);
    git_in(dir, &["config", "user.email", "octryx@example.com"]);
    fs::write(
        dir.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    git_in(dir, &["add", "README.md"]);
    git_in(dir, &["commit", "--quiet", "-m", "initial"]);
}

struct RpcClient {
    relay: Option<PathBuf>,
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
            relay: None,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        if let Some(dir) = &self.relay {
            let mut args = params;
            if method == METHOD_AGENT_SPAWN {
                args["function"] = "worker".into();
            }
            let msg = serde_json::json!({"method":method,"params":args});
            let response = dir.join("response");
            fs::write(dir.join("tmp"), msg.to_string()).unwrap();
            fs::rename(dir.join("tmp"), dir.join("request")).unwrap();
            let result = wait_for_file(&response).await;
            fs::remove_file(response).unwrap();
            return serde_json::from_str(&result).unwrap();
        }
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

async fn wait_for_file(path: &Path) -> String {
    for _ in 0..150 {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi gravado", path.display());
}

#[tokio::test]
async fn agent_spawn_creates_managed_worktree_assigns_task_resolves_lead_and_keeps_worktree() {
    worktree_scenario(false).await;
}
#[tokio::test]
async fn planned_workers_reserve_before_spawn_and_allow_parallel_disjoint_work() {
    worktree_scenario(true).await;
}
async fn worktree_scenario(planned: bool) {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo_with_commit(repo);
    fs::write(repo.join("README.md"), "Projeto sem instruções").unwrap();
    git_in(repo, &["commit", "-qam", "Remove guide"]);

    // Fake harness para o lead e para o worker (com perfil claude-code para testar managed_worktree).
    let lead_script = repo.join("lead_fake.py");
    fs::write(
        &lead_script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["LEAD_TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("Lead ready\n")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&lead_script, fs::Permissions::from_mode(0o755)).unwrap();

    let worker_script = repo.join("worker_claude_fake.py");
    fs::write(
        &worker_script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["WORKER_TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
with open(os.environ["WORKER_CWD_OUT"], "w") as f:
    f.write(os.getcwd())
sys.stdout.write("Quick safety check\n")
sys.stdout.flush()
line = sys.stdin.readline()
with open(os.environ["WORKER_STDIN_OUT"], "w") as f:
    f.write(line)
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&worker_script, fs::Permissions::from_mode(0o755)).unwrap();

    // Note: octryx.toml fica no workdir do lead sem commit, testando fallback de config no agent.spawn.
    fs::write(
        repo.join("octryx.toml"),
        format!(
            r#"[policy]
lead_sandbox = "none"

[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT"]

[agents.claude]
command = "{}"
adapter = "claude-code"
env_allow = ["PATH", "WORKER_TOK_OUT", "WORKER_CWD_OUT", "WORKER_STDIN_OUT"]
"#,
            lead_script.display(),
            worker_script.display()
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

    let lead_tok_file = data_dir.path().join("lead.tok");
    let worker_tok_file = out_tmp.path().join("worker.tok");
    let worker_cwd_file = out_tmp.path().join("worker.cwd");
    let worker_stdin_file = out_tmp.path().join("worker.stdin");

    let mut lead_env = BTreeMap::new();
    lead_env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    lead_env.insert(
        "LEAD_TOK_OUT".to_string(),
        lead_tok_file.display().to_string(),
    );
    lead_env.insert(
        "WORKER_TOK_OUT".to_string(),
        worker_tok_file.display().to_string(),
    );
    lead_env.insert(
        "WORKER_CWD_OUT".to_string(),
        worker_cwd_file.display().to_string(),
    );
    lead_env.insert(
        "WORKER_STDIN_OUT".to_string(),
        worker_stdin_file.display().to_string(),
    );

    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-a3",
                "env": lead_env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(
        spawn_lead.get("error").is_none(),
        "spawn lead falhou: {spawn_lead:?}"
    );
    let lead_tok = wait_for_file(&lead_tok_file).await;

    // Uma janela com saldo baixo protege o agendamento antes de criar branch.
    let mut usage = serde_json::json!({"session_id":"lead-a3","usage":{"account":{"remaining_percent":20,"resets_at":chrono::Utc::now().timestamp()+3600}}});
    let recorded = rpc.call("session.usage", usage.clone()).await;
    assert_eq!(recorded["result"]["alert"], 20, "{recorded}");
    let blocked = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({"token":lead_tok,"profile":"custom"}),
        )
        .await;
    assert!(
        blocked["error"]["message"]
            .as_str()
            .unwrap()
            .contains("20%"),
        "{blocked}"
    );
    assert!(!data_dir.path().join("worktrees").join("lead-a3").exists());
    usage["usage"]["account"]["remaining_percent"] = serde_json::json!(80);
    usage["usage"]["account"]["resets_at"] =
        serde_json::json!(chrono::Utc::now().timestamp() + 7200);
    assert!(
        rpc.call("session.usage", usage)
            .await
            .get("error")
            .is_none()
    );

    // 1. Lead cria task via agent.task_create (D22: requests.task.create com source = lead-a3).
    let task_create_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "TASK-WT-1",
                    "goal": "Implementar feature no worktree",
                    "delivery":planned.then(||serde_json::json!({"resources":["db:user"]})),
                    "acceptance": ["Compila e testa"],
                    "allowed_paths": ["src/**"],
                }
            }),
        )
        .await;
    assert!(
        task_create_resp.get("error").is_none(),
        "agent.task_create falhou: {task_create_resp:?}"
    );
    assert_eq!(task_create_resp["result"]["task_id"], "TASK-WT-1");

    let req_events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("requests.task.create").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(req_events.len(), 1);
    assert_eq!(
        req_events[0].event.source,
        Participant::Agent("lead-a3".into())
    );

    let created_events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.TASK-WT-1.created").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(created_events.len(), 1);
    assert_eq!(created_events[0].event.source, Participant::Core);
    assert_eq!(
        created_events[0].event.causation_id,
        Some(req_events[0].event.id)
    );

    {
        // Mesmo sem plano explícito, o lead precisa de instruções versionadas.
        fs::write(
            repo.join("AGENTS.md"),
            "Edite apenas o componente autorizado.",
        )
        .unwrap();
        fs::write(repo.join("README.md"), "Projeto de teste\ncargo test").unwrap();
        let denied = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({"token":lead_tok,"profile":"claude","task_id":"TASK-WT-1"}),
            )
            .await;
        assert!(
            denied["error"]["message"]
                .as_str()
                .unwrap()
                .contains("commit base"),
            "{denied}"
        );
        assert!(!worker_tok_file.exists());
        assert_eq!(
            git_in(repo, &["worktree", "list", "--porcelain"])
                .matches("worktree ")
                .count(),
            1
        );
        git_in(repo, &["add", "AGENTS.md", "README.md"]);
        git_in(
            repo,
            &["commit", "--quiet", "-m", "Document worker instructions"],
        );
    }
    // 2. Lead chama agent.spawn com task_id e prompt.
    let agent_spawn_resp = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "claude",
                "task_id": "TASK-WT-1",
                "prompt": "Trabalhe na TASK-WT-1",
            }),
        )
        .await;
    assert!(
        agent_spawn_resp.get("error").is_none(),
        "agent.spawn falhou: {agent_spawn_resp:?}"
    );
    let spawned: AgentSpawnResult =
        serde_json::from_value(agent_spawn_resp["result"].clone()).unwrap();
    assert_eq!(
        spawned.worktree,
        data_dir
            .path()
            .join("worktrees")
            .join(spawned.session_id.as_str())
    );
    assert_eq!(spawned.branch, format!("octryx/{}", spawned.session_id));
    assert!(spawned.worktree.is_dir());

    let worker_tok = wait_for_file(&worker_tok_file).await;
    let worker_cwd = wait_for_file(&worker_cwd_file).await;
    assert_eq!(
        fs::canonicalize(&worker_cwd).unwrap(),
        fs::canonicalize(&spawned.worktree).unwrap()
    );

    // Verifica que a task foi atribuída ao worker e iniciada (CREATED -> ASSIGNED -> IN_PROGRESS, rodada 1)
    // e que `.octryx/task.json` foi gravado e excluído do git.
    let task_state = daemon
        .bus()
        .get_task_state(&TaskId::new("TASK-WT-1").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task_state.status, TaskStatus::InProgress);
    assert_eq!(task_state.round, 1);
    assert_eq!(
        task_state.assignee,
        Some(Participant::Agent(spawned.session_id.as_str().to_string()))
    );
    assert!(spawned.worktree.join(".octryx/task.json").is_file());
    assert!(
        git_in(&spawned.worktree, &["status", "--porcelain"]).is_empty(),
        ".octryx/ deve estar excluído do git"
    );

    // Verifica que managed_worktree = true permitiu resposta automática ao modal FolderTrust.
    let startup_events = {
        let mut found = Vec::new();
        for _ in 0..100 {
            found = daemon
                .bus()
                .list(
                    &SubjectFilter::parse(&format!("agents.{}.startup_dialog", spawned.session_id))
                        .unwrap(),
                    Some(1),
                    10,
                )
                .await
                .unwrap();
            if !found.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        found
    };
    assert_eq!(startup_events.len(), 1);
    assert_eq!(startup_events[0].event.payload["action"], "responded");
    assert_eq!(startup_events[0].event.payload["kind"], "folder_trust");

    // 3. Worker vê lead_session_id no whoami e consegue enviar mensagem para "lead" (I3).
    let worker_who: WhoAmIResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_WHOAMI,
            serde_json::json!({ "token": worker_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(
        worker_who.lead_session_id,
        Some(SessionId::new("lead-a3").unwrap())
    );

    // Worker não pode chamar agent.task_create -> ERR_FORBIDDEN.
    let forbidden_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": worker_tok,
                "task": {
                    "id": "TASK-NOPE",
                    "goal": "proibido",
                    "acceptance": ["x"],
                    "allowed_paths": ["*"],
                }
            }),
        )
        .await;
    assert_eq!(forbidden_resp["error"]["code"], ERR_FORBIDDEN);

    let send_to_lead = rpc
        .call(
            METHOD_MSG_SEND,
            serde_json::json!({
                "token": worker_tok,
                "to": "lead",
                "kind": "progress",
                "body": "Comecei a task",
            }),
        )
        .await;
    assert!(
        send_to_lead.get("error").is_none(),
        "send to=lead falhou: {send_to_lead:?}"
    );

    let lead_inbox: InboxReadResult = serde_json::from_value(
        rpc.call(METHOD_INBOX_READ, serde_json::json!({ "token": lead_tok }))
            .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(lead_inbox.items.len(), 1);
    assert_eq!(lead_inbox.items[0].from, spawned.session_id.as_str());
    assert_eq!(lead_inbox.items[0].body, "Comecei a task");

    // 4. agent.status lista o lead e o worker criado por ele (e ambos veem a run).
    let lead_status: AgentStatusResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_STATUS,
            serde_json::json!({ "token": lead_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(lead_status.sessions.len(), 2);
    assert_eq!(lead_status.sessions[0].session_id.as_str(), "lead-a3");
    assert_eq!(lead_status.sessions[1].session_id, spawned.session_id);
    let run_id = lead_status.run_id.as_deref().expect("lead status run_id");
    let runs: Vec<Value> = serde_json::from_value(
        rpc.call(
            METHOD_RUN_LIST,
            serde_json::json!({ "include_ended": false }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert!(runs.iter().any(|run| run["run_id"] == run_id));

    let worker_status: AgentStatusResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_STATUS,
            serde_json::json!({ "token": worker_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(worker_status.sessions.len(), 2);
    assert_eq!(worker_status.run_id.as_deref(), Some(run_id));

    if planned {
        for (id, path, resource, deps) in [
            ("T2", "src/auth/**", "db:auth", vec![]),
            ("T3", "reports/**", "db:reports", vec![]),
            ("T4", "docs/**", "db:user", vec![]),
            ("T5", "other/**", "db:other", vec!["TASK-WT-1"]),
            ("T6", "other/**", "db:other", vec!["missing"]),
        ] {
            let created=rpc.call(METHOD_AGENT_TASK_CREATE,serde_json::json!({"token":lead_tok,"task":{
                "id":id,"goal":"Teste","acceptance":["ok"],"allowed_paths":[path],"delivery":{"resources":[resource],"depends_on":deps}
            }})).await;
            assert_eq!(created.get("error").is_some(), id == "T6", "{created}");
        }
        for (id, expected) in [
            ("T2", "Reserva"),
            ("T4", "db:user"),
            ("T5", "revisão"),
            ("T3", ""),
        ] {
            let reply=rpc.call(METHOD_AGENT_SPAWN,serde_json::json!({"token":lead_tok,"profile":"claude","task_id":id,"prompt":"Teste"})).await;
            if expected.is_empty() {
                assert!(reply.get("error").is_none(), "{reply}");
                let second: AgentSpawnResult =
                    serde_json::from_value(reply["result"].clone()).unwrap();
                assert_ne!(second.worktree, spawned.worktree);
                assert!(second.worktree.is_dir() && spawned.worktree.is_dir());
            } else {
                assert!(
                    reply["error"]["message"]
                        .as_str()
                        .is_some_and(|s| s.contains(expected)),
                    "{reply}"
                );
            }
        }
        let report = rpc
            .call("run.delivery", serde_json::json!({"run_id":run_id}))
            .await;
        let nodes = report["result"]["nodes"].as_array().expect("plano");
        assert_eq!(nodes.iter().filter(|v| v["reserved"] == true).count(), 2);
        assert_eq!(nodes.iter().filter(|v| v["wait"].is_string()).count(), 3);
        daemon.shutdown().await.unwrap();
        return;
    }
    // Uma sessão worker iniciada sem run continua sem o campo no JSON.
    let solo_tok_file = out_tmp.path().join("solo-worker.tok");
    let mut solo_env = lead_env.clone();
    solo_env.insert(
        "LEAD_TOK_OUT".to_string(),
        solo_tok_file.display().to_string(),
    );
    let solo_spawn = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "custom",
                "role": "worker",
                "workdir": repo,
                "session_id": "solo-worker-a3",
                "env": solo_env,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(
        solo_spawn.get("error").is_none(),
        "spawn solo: {solo_spawn:?}"
    );
    let solo_token = wait_for_file(&solo_tok_file).await;
    let solo_status: AgentStatusResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_STATUS,
            serde_json::json!({ "token": solo_token }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(solo_status.run_id, None);
    let solo_status_json = serde_json::to_value(&solo_status).unwrap();
    assert!(solo_status_json.get("run_id").is_none());
    let solo_kill = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "solo-worker-a3" }),
        )
        .await;
    assert!(solo_kill.get("error").is_none());

    // 5. Encerra o worker: worktree e branch continuam existindo (I7) e agent.status reflete Exited.
    let kill_resp = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": spawned.session_id }),
        )
        .await;
    assert!(kill_resp.get("error").is_none());

    assert!(
        spawned.worktree.is_dir(),
        "worktree gerenciado deveria continuar existindo após saída da sessão"
    );
    let branches = git_in(repo, &["branch", "--list", &spawned.branch]);
    assert!(
        branches.contains(&spawned.branch),
        "branch {} deveria permanecer no repo: {branches:?}",
        spawned.branch
    );

    let after_kill_status: AgentStatusResult = serde_json::from_value(
        rpc.call(
            METHOD_AGENT_STATUS,
            serde_json::json!({ "token": lead_tok }),
        )
        .await["result"]
            .clone(),
    )
    .unwrap();
    assert_eq!(after_kill_status.sessions.len(), 2);
    assert!(after_kill_status.sessions[1].state.is_exited());

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn resumed_task_reassigns_to_new_worker_on_same_worktree_and_audits_live_duplicate() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();
        init_git_repo_with_commit(repo);

        let lead_script = repo.join("lead-a6.sh");
        fs::write(
            &lead_script,
            "#!/bin/sh\nprintf '%s' \"$OCTRYX_SESSION_TOKEN\" > \"$LEAD_TOK_OUT\"\nprintf 'lead-ready\\n'\nwhile IFS= read -r line; do printf 'lead:%s\\n' \"$line\"; done\n",
        )
        .unwrap();
        fs::set_permissions(&lead_script, fs::Permissions::from_mode(0o755)).unwrap();
        let worker_script = repo.join("worker-a6.sh");
        fs::write(
            &worker_script,
            "#!/bin/sh\nprintf 'worker-ready\\n'\n[ ! -f committed-before-resume.txt ] || printf 'committed-visible\\n'\n[ ! -f uncommitted-before-resume.txt ] || printf 'uncommitted-visible\\n'\nwhile IFS= read -r line; do printf 'received:%s\\nworker-ready\\n' \"$line\"; done\n",
        )
        .unwrap();
        fs::set_permissions(&worker_script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n\n[agents.lead]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"LEAD_TOK_OUT\"]\n\n[agents.worker]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                lead_script.display(),
                worker_script.display()
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let core = CoreService::with_clock(Arc::clone(daemon.bus()), Arc::new(SystemClock));
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let lead_token_path = data_dir.path().join("lead.token");
        let spawn_lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-a6",
                    "env": {"PATH": std::env::var("PATH").unwrap_or_default(),
                            "LEAD_TOK_OUT": lead_token_path},
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
        let lead_token = wait_for_file(&lead_token_path).await;

        let task_id = TaskId::new("TASK-A6-REUSE").unwrap();
        core.create_task(Task {
            id: task_id.clone(),
            run_id: None,
            parent: None,
            assignee: None,
            repo: repo.display().to_string(),
            base_ref: "main".to_string(),
            base_ref_explicit: false,
        delivery: None,
            goal: "continue after a guardrail".to_string(),
            context: None,
            acceptance: vec!["preserve both files".to_string()],
            allowed_paths: vec!["**".to_string()],
            checks: Vec::new(),
            limits: Limits::default(),
        })
        .await
        .unwrap();
        let first = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({"token": lead_token, "profile": "worker", "task_id": task_id}),
            )
            .await;
        assert!(first.get("error").is_none(), "{first:?}");
        let first: AgentSpawnResult = serde_json::from_value(first["result"].clone()).unwrap();
        let first_worker_info = daemon.sessions().get(&first.session_id).await.unwrap();
        assert_eq!(first_worker_info.workdir, first.worktree);

        let committed = first.worktree.join("committed-before-resume.txt");
        fs::write(&committed, "committed work\n").unwrap();
        git_in(&first.worktree, &["add", "committed-before-resume.txt"]);
        git_in(
            &first.worktree,
            &["commit", "--quiet", "-m", "committed before resume"],
        );
        fs::write(first.worktree.join("octryx.toml"), "arquivo inválido = [").unwrap();
        let uncommitted = first.worktree.join("uncommitted-before-resume.txt");
        fs::write(&uncommitted, "uncommitted work\n").unwrap();

        daemon
            .sessions()
            .kill(&first.session_id, Some(100))
            .await
            .unwrap();
        core.block_task_with_guardrail(
            task_id.clone(),
            &TaskGuardrailPayload {
                guardrail: "round_timeout".to_string(),
                reason: "worker turn timed out".to_string(),
                round: 1,
            },
            None,
        )
        .await
        .unwrap();
        let resume = rpc
            .call(
                METHOD_TASK_RESUME,
                serde_json::json!({"task_id": task_id, "reason": "continue the work"}),
            )
            .await;
        assert!(resume.get("error").is_none(), "{resume:?}");
        let resumed_state = core.get_task(&task_id).await.unwrap();

        let lead_messages = daemon
            .bus()
            .list(
                &SubjectFilter::parse("msgs.lead-a6").unwrap(),
                Some(1),
                20,
            )
            .await
            .unwrap();
        assert!(lead_messages.iter().any(|event| {
            event.event.payload["body"]
                .as_str()
                .is_some_and(|body| body.contains("spawn_agent") && body.contains(task_id.as_str()))
        }));

        let lead_config = fs::read_to_string(repo.join("octryx.toml")).unwrap();
        fs::write(repo.join("octryx.toml"), lead_config.replace("worker_sandbox = \"none\"", "worker_sandbox = \"os\"")).unwrap();
        let run_id = daemon.sessions().run_list(false).await.unwrap()[0].run_id.clone();
        let aplicado = rpc.call("policy.apply", serde_json::json!({"run_id": run_id})).await;
        assert_eq!(aplicado["result"]["aplicado"], true, "{aplicado:?}");
        fs::write(first.worktree.join("octryx.toml"), "[policy]\nworker_sandbox = \"none\"\ndeny_patterns = []\nask_patterns = []\n[notify]\ncommand = []\n").unwrap();
        daemon.sessions().set_sandbox_exec_path_for_test(Some(data_dir.path().join("sandbox-ausente")));
        let bloqueado = rpc.call(METHOD_AGENT_SPAWN, serde_json::json!({"token": lead_token, "profile": "worker", "task_id": task_id})).await;
        assert!(bloqueado.get("error").is_some(), "sandbox do lead deve ser exigido: {bloqueado:?}");
        assert!(bloqueado["error"].to_string().contains("worker_sandbox=os"), "{bloqueado:?}");
        fs::write(repo.join("octryx.toml"), lead_config).unwrap();
        let aplicado = rpc.call("policy.apply", serde_json::json!({"run_id": run_id})).await;
        assert_eq!(aplicado["result"]["aplicado"], true, "{aplicado:?}");
        fs::write(first.worktree.join("octryx.toml"), "arquivo inválido = [").unwrap();
        daemon.sessions().set_sandbox_exec_path_for_test(None);

        let resumed_spawn = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({"token": lead_token, "profile": "worker", "task_id": task_id}),
            )
            .await;
        assert!(
            resumed_spawn.get("error").is_none(),
            "reatribuição falhou: {resumed_spawn:?}"
        );
        let resumed_spawn: AgentSpawnResult =
            serde_json::from_value(resumed_spawn["result"].clone()).unwrap();
        assert_eq!(resumed_spawn.worktree, first.worktree);
        assert_eq!(resumed_spawn.branch, first.branch);
        assert!(committed.is_file());
        assert_eq!(fs::read_to_string(&uncommitted).unwrap(), "uncommitted work\n");

        let state = core.get_task(&task_id).await.unwrap();
        assert_eq!(state.status, TaskStatus::InProgress);
        assert_eq!(state.round, resumed_state.round);
        assert_eq!(state.rounds_total, resumed_state.rounds_total);
        let repo_head = git_in(repo, &["rev-parse", "HEAD"]);
        assert_eq!(state.base_commit.as_deref(), Some(repo_head.as_str()));
        assert_eq!(
            state.assignee,
            Some(Participant::Agent(resumed_spawn.session_id.as_str().to_string()))
        );
        let reassigned = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.TASK-A6-REUSE.reassigned").unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap();
        assert_eq!(reassigned.len(), 1);
        assert_eq!(reassigned[0].event.source, Participant::Core);
        assert_eq!(
            reassigned[0].event.payload["from"],
            serde_json::to_value(Participant::Agent(first.session_id.as_str().to_string()))
                .unwrap()
        );
        assert_eq!(
            reassigned[0].event.payload["to"],
            serde_json::to_value(Participant::Agent(resumed_spawn.session_id.as_str().to_string()))
                .unwrap()
        );

        let task_pty = daemon
            .sessions()
            .get_live_pty(&resumed_spawn.session_id)
            .unwrap();
        let expected = [
            "continuação após a saída do worker anterior",
            "committed-visible",
            "uncommitted-visible",
        ];
        assert!(tokio::task::spawn_blocking(move || {
            task_pty.wait_for_ring(Duration::from_secs(5), |ring| {
                let output = String::from_utf8_lossy(ring);
                expected.iter().all(|part| output.contains(part))
            })
        })
        .await
        .unwrap());

        let live_duplicate = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({"token": lead_token, "profile": "worker", "task_id": task_id}),
            )
            .await;
        assert!(live_duplicate.get("error").is_some(), "{live_duplicate:?}");
        assert!(live_duplicate["error"]["message"]
            .as_str()
            .unwrap()
            .contains("worker responsável"));
        let assign_requests = daemon
            .bus()
            .list(
                &SubjectFilter::parse("requests.task.assign").unwrap(),
                Some(1),
                20,
            )
            .await
            .unwrap();
        assert!(assign_requests.iter().any(|event| {
            event.event.task_id.as_ref() == Some(&task_id)
                && event.event.payload["accepted"] == false
                && event.event.payload["error_kind"] == "worker_alive"
        }));
        assert!(assign_requests.iter().any(|event| {
            event.event.task_id.as_ref() == Some(&task_id)
                && event.event.payload["accepted"] == true
                && event.event.payload["from"]
                    == serde_json::to_value(Participant::Agent(
                        first.session_id.as_str().to_string(),
                    ))
                    .unwrap()
                && event.event.payload["to"]
                    == serde_json::to_value(Participant::Agent(
                        resumed_spawn.session_id.as_str().to_string(),
                    ))
                    .unwrap()
        }));

        daemon.bus().recover_task_projections(true).await.unwrap();
        let rebuilt = core.get_task(&task_id).await.unwrap();
        assert_eq!(rebuilt.status, TaskStatus::InProgress);
        assert_eq!(rebuilt.assignee, state.assignee);

        let missing_wt_task = TaskId::new("TASK-A6-MISSING-WT").unwrap();
        core.create_task(Task {
            id: missing_wt_task.clone(),
            run_id: None,
            parent: None,
            assignee: None,
            repo: repo.display().to_string(),
            base_ref: "main".to_string(),
            base_ref_explicit: false,
        delivery: None,
            goal: "continue in a new worktree if the previous one disappeared".to_string(),
            context: None,
            acceptance: vec!["reassignment succeeds".to_string()],
            allowed_paths: vec!["**".to_string()],
            checks: Vec::new(),
            limits: Limits::default(),
        })
        .await
        .unwrap();
        let first_missing = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_token,
                    "profile": "worker",
                    "task_id": missing_wt_task,
                }),
            )
            .await;
        assert!(first_missing.get("error").is_none(), "{first_missing:?}");
        let first_missing: AgentSpawnResult =
            serde_json::from_value(first_missing["result"].clone()).unwrap();
        daemon
            .sessions()
            .kill(&first_missing.session_id, Some(100))
            .await
            .unwrap();
        fs::remove_dir_all(&first_missing.worktree).unwrap();
        git_in(repo, &["commit", "--quiet", "--allow-empty", "-m", "lead segue"]);
        core.block_task_with_guardrail(
            missing_wt_task.clone(),
            &TaskGuardrailPayload {
                guardrail: "round_timeout".to_string(),
                reason: "worker turn timed out".to_string(),
                round: 1,
            },
            None,
        )
        .await
        .unwrap();
        let resume_missing = rpc
            .call(
                METHOD_TASK_RESUME,
                serde_json::json!({
                    "task_id": missing_wt_task,
                    "reason": "resume without previous worktree",
                }),
            )
            .await;
        assert!(resume_missing.get("error").is_none(), "{resume_missing:?}");
        let new_missing = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_token,
                    "profile": "worker",
                    "task_id": missing_wt_task,
                }),
            )
            .await;
        assert!(new_missing.get("error").is_none(), "{new_missing:?}");
        let new_missing: AgentSpawnResult =
            serde_json::from_value(new_missing["result"].clone()).unwrap();
        assert_ne!(new_missing.worktree, first_missing.worktree);
        assert_ne!(new_missing.branch, first_missing.branch);
        assert!(new_missing.worktree.is_dir());
        let new_head = git_in(repo, &["rev-parse", "HEAD"]);
        assert_ne!(new_head, repo_head);
        assert_eq!(
            core.get_task(&missing_wt_task).await.unwrap().base_commit,
            Some(new_head)
        );
        assert_eq!(
            core.get_task(&missing_wt_task).await.unwrap().assignee,
            Some(Participant::Agent(new_missing.session_id.as_str().to_string()))
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("task A6 timed out");
}

struct NoopDetector;

impl StateDetector for NoopDetector {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }
    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }
    fn on_screen(&mut self, _screen: &dyn ScreenView) -> Option<StateChange> {
        None
    }
    fn on_hook(&mut self, _event: &octryx_adapters::HookEvent) -> Option<StateChange> {
        None
    }
    fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
        None
    }
    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        Some(StateChange {
            state: SessionState::Exited { code },
            source: octryx_core::StateSource::Process,
            detail: "exit".to_string(),
        })
    }
    fn on_startup_screen(&mut self, _screen: &dyn ScreenView) -> Option<StartupDialog> {
        None
    }
}

struct FakeTrustAdapter {
    trust_file: PathBuf,
    preexisting_key: String,
    script: PathBuf,
}

impl Adapter for FakeTrustAdapter {
    fn id(&self) -> &str {
        "fake-trust"
    }

    fn prepare(&self, _spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        let mut env = BTreeMap::new();
        env.insert("SHELL".to_string(), "/bin/sh".to_string());
        Ok(SpawnPlan {
            program: self.script.display().to_string(),
            args: Vec::new(),
            env,
            files: Vec::<PlannedFile>::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }

    fn detector(&self, _spec: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(NoopDetector)
    }

    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn check_version(&self, output: &str) -> octryx_adapters::VersionCheck {
        octryx_adapters::VersionCheck::compare("1.0.0", output)
    }

    fn trust_entries(&self, spec: &SessionSpec) -> Vec<TrustEntry> {
        vec![
            TrustEntry {
                config_file: self.trust_file.clone(),
                key: self.preexisting_key.clone(),
            },
            TrustEntry {
                config_file: self.trust_file.clone(),
                key: spec.workdir.display().to_string(),
            },
        ]
    }

    fn trust_entry_exists(&self, entry: &TrustEntry) -> Result<bool, AdapterError> {
        let Ok(raw) = fs::read_to_string(&entry.config_file) else {
            return Ok(false);
        };
        let val: Value = serde_json::from_str(&raw).map_err(|e| AdapterError::InvalidAdapter {
            reason: e.to_string(),
        })?;
        Ok(val
            .get("trusted")
            .and_then(Value::as_object)
            .is_some_and(|map| map.contains_key(&entry.key)))
    }

    fn forget_trust(&self, entry: &TrustEntry) -> Result<(), AdapterError> {
        let raw = fs::read_to_string(&entry.config_file)?;
        let mut val: Value =
            serde_json::from_str(&raw).map_err(|e| AdapterError::InvalidAdapter {
                reason: e.to_string(),
            })?;
        if let Some(map) = val.get_mut("trusted").and_then(Value::as_object_mut) {
            map.remove(&entry.key);
        }
        fs::write(
            &entry.config_file,
            serde_json::to_string_pretty(&val).unwrap(),
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn trust_cleanup_i8_removes_only_entries_created_during_session() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    let trust_file = data_dir.path().join("fake-harness-config.json");

    let preexisting_key = "/Users/example/preexisting-project".to_string();
    fs::write(
        &trust_file,
        serde_json::to_string_pretty(&serde_json::json!({
            "trusted": {
                preexisting_key.clone(): true
            },
            "otherSetting": 42
        }))
        .unwrap(),
    )
    .unwrap();

    // Script simula o harness gravando o workdir atual no arquivo de confiança ao aceitar o modal.
    let script = workdir.join("write_trust.py");
    fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os
path = os.environ["TRUST_FILE"]
with open(path, "r") as f:
    data = json.load(f)
data.setdefault("trusted", {})[os.environ["TRUST_KEY"]] = True
with open(path, "w") as f:
    json.dump(data, f, indent=2)
"#,
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TRUST_FILE\", \"TRUST_KEY\"]\n",
            script.display()
        ),
    )
    .unwrap();

    let bus: Arc<dyn EventBus> =
        Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
    let service = SessionService::new(
        Arc::clone(&bus),
        Arc::new(SystemClock),
        data_dir.path().to_path_buf(),
    );

    let adapter = Box::new(FakeTrustAdapter {
        trust_file: trust_file.clone(),
        preexisting_key: preexisting_key.clone(),
        script: script.clone(),
    });

    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    env.insert("TRUST_FILE".to_string(), trust_file.display().to_string());
    env.insert("TRUST_KEY".to_string(), workdir.display().to_string());

    let sid = SessionId::new("sess-i8").unwrap();
    service
        .spawn_with_adapter(
            SessionSpawnParams {
                profile: "custom".to_string(),
                role: SessionRole::Worker,
                workdir: workdir.to_path_buf(),
                session_id: Some(sid.clone()),
                task_id: None,
                extra_args: vec![],
                env,
                cols: 80,
                rows: 24,
                managed_worktree: true,
                no_sandbox: false,
            },
            adapter,
        )
        .await
        .unwrap();

    // Aguarda a sessão encerrar naturalmente e o supervisor executar forget_trust.
    for _ in 0..100 {
        let info = service.get(&sid).await.unwrap();
        if info.state.is_exited() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let final_info = service.get(&sid).await.unwrap();
    assert!(final_info.state.is_exited());

    let after_raw = fs::read_to_string(&trust_file).unwrap();
    let after: Value = serde_json::from_str(&after_raw).unwrap();
    let trusted = after["trusted"].as_object().unwrap();

    assert_eq!(
        trusted.get(&preexisting_key).and_then(Value::as_bool),
        Some(true),
        "entrada pré-existente deveria ser preservada: {after_raw}"
    );
    assert!(
        !trusted.contains_key(&workdir.display().to_string()),
        "entrada gravada durante a sessão deveria ser removida por I8: {after_raw}"
    );
    assert_eq!(after["otherSetting"], 42);

    service.shutdown_all().await;
}

/// O modelo e o esforço do perfil chegam ao comando de cada harness, e a linha de comando vence.
#[tokio::test]
async fn profile_model_and_effort_reach_the_harness_command() {
    let data_dir = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo_with_commit(repo);
    let script = repo.join("fake-harness.sh");
    fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut toml = String::from("[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"none\"\n");
    for (name, adapter) in [
        ("claude", "claude-code"),
        ("codex", "codex"),
        ("agy", "antigravity"),
        ("kiro", "kiro"),
        ("other", "pty-generic"),
    ] {
        toml.push_str(&format!(
            "\n[agents.{name}]\ncommand = \"{}\"\nadapter = \"{adapter}\"\nmodel = \"m-1\"\neffort = \"high\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ));
    }
    fs::write(repo.join("octryx.toml"), toml).unwrap();
    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let flags = ["--model", "m-1", "--effort", "high"];
    for (sid, profile, extra, expected) in [
        ("m-claude", "claude", vec![], flags),
        ("m-agy", "agy", vec![], flags),
        ("m-kiro", "kiro", vec![], flags),
        (
            "m-codex",
            "codex",
            vec![],
            ["--model", "m-1", "-c", "model_reasoning_effort=\"high\""],
        ),
        (
            "m-user",
            "claude",
            vec!["--model", "m-2"],
            ["--effort", "high", "--model", "m-2"],
        ),
    ] {
        let spawned = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": profile, "role": "worker", "workdir": repo,
                    "session_id": sid, "extra_args": extra, "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{sid}: {spawned:?}");
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse(&format!("agents.{sid}.spawned")).unwrap(),
                None,
                10,
            )
            .await
            .unwrap();
        let args: Vec<&str> = events[0].event.payload["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|arg| arg.as_str().unwrap())
            .collect();
        assert!(args.ends_with(&expected), "{sid}: {args:?}");
        assert_eq!(
            args.iter().filter(|arg| **arg == "--model").count(),
            1,
            "{sid}: {args:?}"
        );
        rpc.call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": sid, "grace_ms": 50 }),
        )
        .await;
    }

    let refused = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "other", "role": "worker", "workdir": repo,
                "session_id": "m-other", "cols": 80, "rows": 24,
            }),
        )
        .await;
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("não aceita `model`"), "{message}");
    daemon.shutdown().await.unwrap();
}

/// `base_ref` explícito decide de onde o worktree parte; omitido, vale o HEAD do lead.
#[tokio::test]
async fn agent_spawn_starts_worktree_from_explicit_base_ref_only() {
    check_worktree_base(false).await;
}

#[tokio::test]
async fn workspace_binds_task_run_and_worktree_to_selected_project() {
    const NAME: &str = "workspace_binds_task_run_and_worktree_to_selected_project";
    // O próprio executável de teste serve de lead para que o socket veja
    // o PID real da sessão. Somente o cache privado permite a troca de fixtures.
    if std::env::args()
        .skip(1)
        .eq(["--exact", NAME, "--nocapture", "--test-threads=3"])
    {
        let dir = std::env::temp_dir();
        use std::io::Write;
        use std::process::Stdio;
        assert!(std::env::var_os("FAKE_CREDENTIAL").is_none());
        let shell = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                r#"
            printf ok > "$TMPDIR/control" && test "$(cat "$TMPDIR/control")" = ok || exit 1
            if cat ../../api/README.md || cat link; then exit 2; fi
            if (printf x > ../../api/forbidden) || (printf x > ../forbidden); then exit 3; fi
            exit 0
        "#,
            )
            .status()
            .unwrap();
        fs::write(dir.join("shell"), shell.to_string()).unwrap();
        let mut mcp = Command::new(project_cli())
            .arg("mcp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        mcp.stdin
            .take()
            .unwrap()
            .write_all(
                br#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"github","arguments":{}}}
"#,
            )
            .unwrap();
        let response = mcp.wait_with_output().unwrap();
        fs::write(dir.join("mcp"), response.stdout).unwrap();
        let data = PathBuf::from(std::env::var_os("OCTRYX_DATA_DIR").unwrap());
        let mut client = RpcClient::connect(&data.join("octryxd.sock")).await;
        fs::write(
            dir.join("token"),
            std::env::var("OCTRYX_SESSION_TOKEN").unwrap(),
        )
        .unwrap();
        loop {
            let path = dir.join("request");
            if let Ok(bytes) = fs::read(&path) {
                fs::remove_file(path).unwrap();
                let req: Value = serde_json::from_slice(&bytes).unwrap();
                let answer = client
                    .call(req["method"].as_str().unwrap(), req["params"].clone())
                    .await;
                fs::write(dir.join("out"), answer.to_string()).unwrap();
                fs::rename(dir.join("out"), dir.join("response")).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    if let Some(parent) = std::env::var_os("OCTRYX_TEST_PROJECT_PARENT") {
        let parent = PathBuf::from(parent);
        assert!(parent.starts_with("/tmp") && parent == std::env::home_dir().unwrap());
        assert!(!parent.join(".config").exists());
        check_worktree_base(true).await;
        return;
    }
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env_remove("OCTRYX_SESSION_TOKEN")
        .env_remove("OCTRYX_DATA_DIR")
        .env("HOME", home.path())
        .env("TMPDIR", home.path())
        .env("OCTRYX_TEST_PROJECT_PARENT", home.path())
        .status()
        .unwrap();
    assert!(status.success());
}

fn project_cli() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_octryxd")).with_file_name("octryx")
}

async fn check_worktree_base(multi: bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let data_dir = TempDir::new().unwrap();
        let repo_tmp = TempDir::new().unwrap();
        let selected = repo_tmp.path().join("web");
        let repo = if multi {
            fs::create_dir(&selected).unwrap();
            let api = repo_tmp.path().join("api");
            fs::create_dir(&api).unwrap();
            init_git_repo_with_commit(&api);
            fs::write(repo_tmp.path().join("octryx.workspace.toml"),"
[[projects]]
id='frontend'
path='web'
base='main'
depends_on=['backend']
[[projects]]
id='backend'
path='api'
base='main'
").unwrap();
            selected.as_path()
        } else {
            repo_tmp.path()
        };
        init_git_repo_with_commit(repo);
        let script = repo.join("agent_fake.sh");
        fs::write(
            &script,
            "#!/bin/sh\n[ -n \"$LEAD_TOK_OUT\" ] && printf %s \"$OCTRYX_SESSION_TOKEN\" > \"$LEAD_TOK_OUT\"\nsleep 30\n",
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[policy]\nlead_sandbox = \"none\"\n\n[notify]\ncommand = []\n\n[agents.lead]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"LEAD_TOK_OUT\"]\n\n[agents.worker]\ncommand = \"{0}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                script.display()
            ),
        )
        .unwrap();
        if multi {
            let home=std::env::home_dir().unwrap();
            let global=octryx_core::OctryxConfig::global_path(&home);
            fs::create_dir_all(global.parent().unwrap()).unwrap();
            let worker=home.join("worker.sh");
            fs::write(&worker,"#!/bin/sh\nsleep 30\n").unwrap();
            fs::set_permissions(&worker,fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(global,format!(r#"
[notify]
command=[]
[agents.lead]
command="{}"
adapter="pty-generic"
env_allow=["PATH","FAKE_CREDENTIAL"]
[agents.worker]
command="{}"
adapter="pty-generic"
env_allow=["PATH"]
[agents.absent]
command="/nonexistent/octryx-test"
adapter="pty-generic"
[agents.exhausted]
command="{1}"
adapter="pty-generic"
env_allow=["PATH"]
[run.agent_budgets]
exhausted=0
[agents.alternate]
command="{1}"
adapter="pty-generic"
env_allow=["PATH"]
[agents.independent]
command="/bin/false"
adapter="pty-generic"
[run.routes.worker]
standard=["absent","independent","exhausted","worker","alternate"]
complex=["alternate"]
[workflows.test]
lead="lead"
roles=["worker","reviewer"]
[functions.lead]
profile="lead"
allow=["agent.delegate","task.create","status","run.pause"]
delegate=["worker"]
[functions.worker]
profile="worker"
allow=["status"]
[functions.reviewer]
profile="independent"
allow=["review.submit"]
"#,std::env::current_exe().unwrap().display(),worker.display())).unwrap();
            fs::write(repo.join("octryx.toml"),"workflow='test'").unwrap();
        }
        git_in(repo, &["add", "."]);
        git_in(repo, &["commit", "--quiet", "-m", "config"]);
        let main_commit = git_in(repo, &["rev-parse", "HEAD"]);
        git_in(repo, &["tag", "-a", "v1", "-m", "v1"]);
        git_in(repo, &["checkout", "--quiet", "-b", "feature"]);
        git_in(
            repo,
            &["commit", "--quiet", "--allow-empty", "-m", "feature"],
        );
        let lead_head = git_in(repo, &["rev-parse", "HEAD"]);
        assert_ne!(main_commit, lead_head);

        let config=DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        };
        let daemon=if multi {octryxd::start_daemon_with_octryx_bin(config,project_cli()).await} else {start_daemon(config).await}.unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let token_path = data_dir.path().join("lead.token");
        let workdir = if multi {
            let sub = repo.join("src");
            fs::create_dir(&sub).unwrap();
            std::os::unix::fs::symlink("../../api/README.md",sub.join("link")).unwrap();
            fs::copy(repo.join("octryx.toml"), sub.join("octryx.toml")).unwrap();
            sub
        } else {
            repo.to_owned()
        };
        let extra=if multi {vec!["--exact","workspace_binds_task_run_and_worktree_to_selected_project","--nocapture","--test-threads=3"]} else {vec![]};
        let lead = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "lead", "role": "lead", "workdir": workdir,
                    "session_id": "lead-base", "extra_args": extra,
                    "env": {"PATH": std::env::var("PATH").unwrap_or_default(),
                            "FAKE_CREDENTIAL":"fixture","LEAD_TOK_OUT": token_path},
                    "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(lead.get("error").is_none(), "{lead:?}");
        let token_path=if multi {
            let cache=fs::read_dir(std::env::temp_dir()).unwrap().flatten().find(|e|e.file_name().to_string_lossy().starts_with("octryx-cache-")).unwrap();
            cache.path().join("tmp/token")
        } else {token_path};
        let token = wait_for_file(&token_path).await;
        if multi {
            let dir=token_path.parent().unwrap();
            assert_eq!(fs::read_to_string(dir.join("shell")).unwrap(),"exit status: 0");
            assert!(!repo.join("forbidden").exists());
            assert!(!repo_tmp.path().join("api/forbidden").exists());
            let output=fs::read_to_string(dir.join("mcp")).unwrap();
            let replies:Vec<Value>=output.lines().map(|l|serde_json::from_str(l).unwrap()).collect();
            assert_eq!(replies.len(),2,"{output}");
            let tools=replies[0]["result"]["tools"].as_array().unwrap();
            assert!(tools.iter().any(|t|t["name"]=="spawn_agent"),"{output}");
            assert!(tools.iter().all(|t|t["name"]!="github" && t["name"]!="flow"));
            assert!(replies[1]["result"]["isError"]==true || replies[1].get("error").is_some(),"{output}");
            let outside=rpc.call(METHOD_AGENT_STATUS,serde_json::json!({"token":token})).await;
            assert_eq!(outside["error"]["code"],ERR_FORBIDDEN,"{outside}");
            let api=repo_tmp.path().join("api");
            fs::create_dir(api.join("src")).unwrap();
            fs::write(api.join("octryx.toml"),"workflow='test'").unwrap();
            let second=rpc.call(METHOD_SESSION_SPAWN,serde_json::json!({
                "profile":"lead","role":"lead","workdir":api.join("src"),"session_id":"lead-api","extra_args":extra,
                "env":{"PATH":std::env::var("PATH").unwrap_or_default()},"cols":80,"rows":24
            })).await;
            assert!(second.get("error").is_none(),"{second}");
            let other_cache=fs::read_dir(std::env::temp_dir()).unwrap().flatten().find(|e|e.file_name().to_string_lossy().starts_with("octryx-cache-") && !token_path.starts_with(e.path())).unwrap();
            let other=wait_for_file(&other_cache.path().join("tmp/token")).await;
            rpc.relay=Some(token_path.parent().unwrap().to_owned());
            let wrong_project=rpc.call(METHOD_AGENT_STATUS,serde_json::json!({"token":other})).await;
            assert_eq!(wrong_project["error"]["code"],ERR_FORBIDDEN);
            let swapped=rpc.call(METHOD_AGENT_STATUS,serde_json::json!({"token":"other"})).await;
            assert_eq!(swapped["error"]["code"],ERR_FORBIDDEN,"{swapped}");
            let kill=rpc.call(METHOD_SESSION_KILL,serde_json::json!({"session_id":"lead-api"})).await;
            assert_eq!(kill["error"]["code"],ERR_FORBIDDEN);
            let read=rpc.call(METHOD_RUN_LIST,serde_json::json!({})).await;
            assert_eq!(read["error"]["code"],ERR_FORBIDDEN,"{read}");
        }

        if multi {
            let status = rpc.call(METHOD_AGENT_STATUS, serde_json::json!({"token":token})).await;
            assert_eq!(status["result"]["project"],"frontend","{status}");
            let wrong = rpc.call(METHOD_AGENT_TASK_CREATE, serde_json::json!({"token":token,"task":{
                "id":"TASK-WRONG","repo":"backend","goal":"g","acceptance":["a"],"allowed_paths":["**"]
            }})).await;
            assert_eq!(wrong["error"]["code"],ERR_FORBIDDEN,"{wrong}");
        }
        let cases = [
            ("TASK-OMITTED", None, if multi { &main_commit } else { &lead_head }),
            ("TASK-MAIN", Some("main"), &main_commit),
            ("TASK-TAG", Some("v1"), &main_commit),
            ("TASK-SHA", Some(main_commit.as_str()), &main_commit),
            ("TASK-FEATURE", Some("feature"), &lead_head),
        ];
        for (id, base_ref, expected) in cases {
            let mut task = serde_json::json!({
                "id": id, "goal": "g", "acceptance": ["a"], "allowed_paths": [format!("src/{id}/**")],
            });
            if multi && id=="TASK-FEATURE" {task["acceptance"]=serde_json::json!(["a","b","c"]);}
            if let Some(base_ref) = base_ref {
                task["base_ref"] = base_ref.into();
            }
            let created = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({"token": token, "task": task}),
                )
                .await;
            assert!(created.get("error").is_none(), "{id}: {created:?}");
            // A diferença entre omitido e explícito vem do log de eventos, não da memória.
            daemon.bus().recover_task_projections(true).await.unwrap();
            if multi {
                let state = daemon.bus().get_task_state(&TaskId::new(id).unwrap())
                    .await.unwrap().unwrap();
                assert_eq!(state.contract.unwrap().repo,"frontend");
                assert!(!repo_tmp.path().join(".git").exists());
            }
            let spawned = rpc
                .call(
                    METHOD_AGENT_SPAWN,
                    serde_json::json!({"token": token, "profile": "worker", "task_id": id}),
                )
                .await;
            assert!(spawned.get("error").is_none(), "{id}: {spawned:?}");
            let spawned: AgentSpawnResult =
                serde_json::from_value(spawned["result"].clone()).unwrap();
            if multi {
                let info=daemon.sessions().get(&spawned.session_id).await.unwrap();
                assert_eq!(info.profile,if id=="TASK-FEATURE" {"alternate"}else{"worker"});
                assert_eq!(info.function.as_deref(),Some("worker"));
                if id=="TASK-OMITTED" {
                    let response=rpc.call(METHOD_AGENT_SPAWN,serde_json::json!({"token":token,"profile":"worker"})).await;
                    assert!(response["error"]["message"].as_str().is_some_and(|s|s.contains("limite de 1")),"{response}");
                }
            }
            assert_eq!(
                &git_in(&spawned.worktree, &["rev-parse", "HEAD"]),
                expected,
                "{id}"
            );
            daemon
                .sessions()
                .kill(&spawned.session_id, Some(100))
                .await
                .unwrap();
        }

        if multi {
            // Após duas tentativas encerradas, a mesma tarefa passa ao próximo perfil.
            let mut original:Option<(PathBuf,String)>=None;
            for expected in ["worker","alternate"] {
                let response=rpc.call(METHOD_AGENT_SPAWN,serde_json::json!({"token":token,"task_id":"TASK-MAIN"})).await;
                assert!(response.get("error").is_none(),"{response}");
                let next:AgentSpawnResult=serde_json::from_value(response["result"].clone()).unwrap();
                let info=daemon.sessions().get(&next.session_id).await.unwrap();
                assert_eq!(info.profile,expected);
                if let Some((ref path,ref branch))=original{
                    assert_eq!(path,&next.worktree);
                    assert_eq!(branch,&next.branch);
                    assert_eq!(fs::read_to_string(path.join("pending")).unwrap(),"preserve");
                }else{
                    fs::write(next.worktree.join("pending"),"preserve").unwrap();
                    original=Some((next.worktree.clone(),next.branch.clone()));
                }
                assert_eq!(git_in(&next.worktree,&["rev-parse","HEAD"]),main_commit);
                daemon.sessions().kill(&next.session_id,Some(100)).await.unwrap();
            }
        }
        let refs = |repo: &Path| git_in(repo, &["for-each-ref", "--format=%(refname) %(objectname)"]);
        let worktrees = |repo: &Path| git_in(repo, &["worktree", "list", "--porcelain"]);
        let (refs_before, worktrees_before) = (refs(repo), worktrees(repo));
        let folders = || {
            fs::read_dir(data_dir.path().join("worktrees"))
                .unwrap()
                .count()
        };
        let folders_before = folders();
        for (id, base_ref) in [
            ("TASK-MISSING", "nao-existe"),
            ("TASK-OPTION", "--detach"),
            ("TASK-SPACE-OPTION", " -f"),
            ("TASK-EMPTY", ""),
            ("TASK-RANGE", "main..feature"),
        ] {
            let failed = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({"token": token, "task": {
                        "id": id, "goal": "g", "acceptance": ["a"], "allowed_paths": ["**"],
                        "base_ref": base_ref,
                    }}),
                )
                .await;
            let message = failed["error"]["message"].as_str().unwrap_or_default();
            assert!(message.contains("base_ref"), "{id}: {failed:?}");
            assert_eq!(refs(repo), refs_before, "{id}");
            assert_eq!(worktrees(repo), worktrees_before, "{id}");
            assert_eq!(folders(), folders_before, "{id}");
        }

        // Referência válida na criação e apagada antes do spawn: o worker não sobe nem deixa rastro.
        git_in(repo, &["tag", "some"]);
        let created = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({"token": token, "task": {
                    "id": "TASK-GONE", "goal": "g", "acceptance": ["a"], "allowed_paths": ["gone/**"],
                    "base_ref": "some",
                }}),
            )
            .await;
        assert!(created.get("error").is_none(), "{created:?}");
        git_in(repo, &["tag", "-d", "some"]);
        let failed = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({"token": token, "profile": "worker", "task_id": "TASK-GONE"}),
            )
            .await;
        let message = failed["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains("base_ref"), "{failed:?}");
        assert_eq!(refs(repo), refs_before);
        assert_eq!(worktrees(repo), worktrees_before);
        assert_eq!(folders(), folders_before);
        if multi {
            let pause=rpc.call(octryx_core::api::METHOD_RUN_PAUSE,serde_json::json!({"token":token,"reason":"user_pause"})).await;
            assert!(pause.get("error").is_none(),"{pause}");
            let blocked=rpc.call(METHOD_AGENT_TASK_CREATE,serde_json::json!({"token":token,"task":{
                "id":"TASK-PAUSED","goal":"g","acceptance":["a"],"allowed_paths":["**"]
            }})).await;
            assert_eq!(blocked["error"]["code"],ERR_FORBIDDEN,"{blocked}");
        }
        daemon.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

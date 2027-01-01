use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use octryx_adapters::{Adapter, AdapterError, SessionSpec, SpawnPlan, StateDetector, VersionCheck};
use octryx_core::api::{
    AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE, METHOD_SESSION_KILL,
    METHOD_SESSION_SPAWN, METHOD_TASK_RESUME, METHOD_TASK_SIGNAL,
};
use octryx_core::{
    Event, OscSequence, ScreenView, SessionState, StartupDialog, StateChange, SubjectFilter,
    TaskId, TaskStatus,
};
use octryxd::{DaemonConfig, start_daemon_with_octryx_bin};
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

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git_in(dir, &["init", "--quiet", "-b", "main"]);
    git_in(dir, &["config", "user.name", "Octryx Test"]);
    git_in(dir, &["config", "user.email", "octryx@example.com"]);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn v() -> i32 { 0 }\n").unwrap();
    std::fs::write(
        dir.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    git_in(dir, &["add", "src/lib.rs", "README.md"]);
    git_in(dir, &["commit", "--quiet", "-m", "initial"]);
}

fn workspace_octryx_binary() -> PathBuf {
    let octryx = Path::new(env!("CARGO_BIN_EXE_octryxd")).with_file_name("octryx");
    assert!(
        octryx.is_file(),
        "binário octryx ausente em {}; compile octryx-cli antes de rodar este teste",
        octryx.display()
    );
    octryx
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

async fn wait_for_file(path: &Path) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi gravado", path.display());
}

async fn list_task_events(daemon: &octryxd::DaemonHandle, task_id: &str) -> Vec<Event> {
    let filter = SubjectFilter::parse(&format!("tasks.{task_id}.>")).unwrap();
    daemon
        .bus()
        .list(&filter, Some(1), 200)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.event)
        .collect()
}

async fn wait_for_event(daemon: &octryxd::DaemonHandle, task_id: &str, event_type: &str) -> Event {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        let events = list_task_events(daemon, task_id).await;
        if let Some(ev) = events.into_iter().find(|e| e.event_type == event_type) {
            return ev;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("evento '{event_type}' não chegou para {task_id}");
}

async fn wait_for_status(
    daemon: &octryxd::DaemonHandle,
    task_id: &TaskId,
    expected: TaskStatus,
) -> octryx_core::TaskState {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Some(state) = daemon.bus().get_task_state(task_id).await.unwrap()
            && state.status == expected
        {
            return state;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let last = daemon.bus().get_task_state(task_id).await.unwrap();
    let events = list_task_events(daemon, task_id.as_str()).await;
    panic!(
        "task {task_id} não chegou em {expected:?}; estado atual: {last:?}; eventos: {events:?}"
    );
}

struct NullDetector;
impl StateDetector for NullDetector {
    fn on_output(&mut self, _: &[u8]) -> Option<StateChange> {
        None
    }
    fn on_osc(&mut self, _: &OscSequence) -> Option<StateChange> {
        None
    }
    fn on_screen(&mut self, _: &dyn ScreenView) -> Option<StateChange> {
        None
    }
    fn on_hook(&mut self, _: &octryx_adapters::HookEvent) -> Option<StateChange> {
        None
    }
    fn on_silence(&mut self, _: Duration) -> Option<StateChange> {
        None
    }
    fn on_exit(&mut self, _: Option<i32>) -> Option<StateChange> {
        None
    }
    fn on_startup_screen(&mut self, _: &dyn ScreenView) -> Option<StartupDialog> {
        None
    }
}

struct ApprovingReviewerAdapter {
    program: PathBuf,
}

impl Adapter for ApprovingReviewerAdapter {
    fn id(&self) -> &str {
        "fake-reviewer"
    }

    fn prepare(&self, _: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        Err(AdapterError::Unsupported {
            adapter: "fake-reviewer".into(),
            operation: "prepare".into(),
        })
    }

    fn detector(&self, _: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(NullDetector)
    }

    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn check_version(&self, _: &str) -> VersionCheck {
        VersionCheck::not_applicable()
    }

    fn oneshot_plan(&self, _: &SessionSpec, _: &str, _: &str) -> Result<SpawnPlan, AdapterError> {
        Ok(SpawnPlan {
            program: self.program.display().to_string(),
            args: vec![],
            env: BTreeMap::new(),
            files: vec![],
            git_exclude: vec![],
            warnings: vec![],
        })
    }

    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        Ok(stdout.trim().to_string())
    }
}

fn write_approving_reviewer(dir: &Path) -> Arc<dyn Adapter + Send + Sync> {
    let script = dir.join("fake-reviewer.sh");
    write_exec(
        &script,
        r#"#!/bin/sh
cat <<'EOF'
{"verdict":"approved","summary":"ok","items":[]}
EOF
"#,
    );
    Arc::new(ApprovingReviewerAdapter { program: script })
}

fn write_tok_agent(dir: &Path, name: &str) -> PathBuf {
    let script = dir.join(name);
    write_exec(
        &script,
        r#"#!/bin/sh
printf '%s' "$OCTRYX_SESSION_TOKEN" > "$TOK_OUT"
exec sleep 60
"#,
    );
    script
}

fn write_fake_sandbox(path: &Path) {
    // O daemon macOS invoca `<sandbox> -f <profile> <programa> ...`; pulamos `-f <profile>`.
    write_exec(
        path,
        r#"#!/bin/sh
if [ "$1" = "-f" ]; then
    shift 2
elif [ "$1" = "--rules" ]; then
    shift 3
fi
exec "$@"
"#,
    );
}

fn env_with_temp(home: &Path, tmpdir: &Path, tok_out: &Path) -> Value {
    serde_json::json!({
        "PATH": std::env::var("PATH").unwrap_or_default(),
        "HOME": home.display().to_string(),
        "TMPDIR": tmpdir.display().to_string(),
        "TOK_OUT": tok_out.display().to_string(),
    })
}

async fn spawn_lead_and_worker(
    rpc: &mut RpcClient,
    repo: &Path,
    home: &Path,
    tmpdir: &Path,
    tok_out: &Path,
    lead_id: &str,
    task: Value,
) -> (String, AgentSpawnResult, String) {
    fs::write(tok_out, "").unwrap();
    let lead_resp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "agent_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": lead_id,
                "env": env_with_temp(home, tmpdir, tok_out),
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(lead_resp.get("error").is_none(), "{lead_resp:?}");
    let lead_tok = wait_for_file(tok_out).await;

    let created = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({ "token": lead_tok, "task": task }),
        )
        .await;
    assert!(created.get("error").is_none(), "{created:?}");

    fs::write(tok_out, "").unwrap();
    let spawn_resp = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "agent_fake",
                "task_id": task["id"],
            }),
        )
        .await;
    assert!(spawn_resp.get("error").is_none(), "{spawn_resp:?}");
    let spawned: AgentSpawnResult = serde_json::from_value(spawn_resp["result"].clone()).unwrap();
    let worker_tok = wait_for_file(tok_out).await;
    (lead_tok, spawned, worker_tok)
}

async fn commit_and_submit(rpc: &mut RpcClient, worktree: &Path, worker_tok: &str, content: &str) {
    submit_file(rpc, worktree, worker_tok, "src/lib.rs", content).await;
}

async fn submit_file(
    rpc: &mut RpcClient,
    worktree: &Path,
    worker_tok: &str,
    path: &str,
    content: &str,
) {
    fs::write(worktree.join(path), content).unwrap();
    git_in(worktree, &["add", path]);
    git_in(worktree, &["commit", "--quiet", "-am", "entrega"]);
    let commit = git_in(worktree, &["rev-parse", "HEAD"]);
    let sig = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({
                "token": worker_tok,
                "signal": { "kind": "submitted", "commit": commit },
            }),
        )
        .await;
    assert!(sig.get("error").is_none(), "{sig:?}");
}

#[tokio::test]
async fn checks_runner_error_retries_once_and_succeeds_on_second_attempt() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let root = TempDir::new().unwrap();
        let data_dir = TempDir::new().unwrap();
        let home = root.path().join("home");
        let tmpdir = root.path().join("tmp");
        let repo = root.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        init_git_repo(&repo);

        let agent = write_tok_agent(root.path(), "agent.sh");
        let fake_sandbox = root.path().join("fake-sandbox.sh");
        write_fake_sandbox(&fake_sandbox);
        let tok_out = root.path().join("tok.out");
        let marker = root.path().join("check-ran");

        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\nchecks_network = \"allow\"\n\n[roles]\nreviewer = {{ profile = \"agent_fake\" }}\n\n[agents.agent_fake]\ncommand = {:?}\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\", \"TOK_OUT\"]\n",
                agent.display().to_string(),
            ),
        )
        .unwrap();
        git_in(&repo, &["add", "octryx.toml"]);
        git_in(&repo, &["commit", "--quiet", "-m", "config"]);

        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig {
                data_dir: data_dir.path().to_path_buf(),
                rebuild_projections: false,
            },
            workspace_octryx_binary(),
        )
        .await
        .unwrap();
        daemon
            .sessions()
            .set_sandbox_exec_path_for_test(Some(fake_sandbox.clone()));
        daemon
            .sessions()
            .set_reviewer_adapter_override(write_approving_reviewer(root.path()));
        daemon
            .sessions()
            .set_checks_retry_override(Duration::from_millis(600));

        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let (_lead_tok, spawned, worker_tok) = spawn_lead_and_worker(
            &mut rpc,
            &repo,
            &home,
            &tmpdir,
            &tok_out,
            "lead-retry",
            serde_json::json!({
                "id": "T-RETRY-OK",
                "goal": "Retentar erro do executor",
                "acceptance": ["check passa na 2a tentativa"],
                "allowed_paths": ["src/**"],
                "checks": [format!("touch '{}'", marker.display())],
            }),
        )
        .await;

        // Remove o sandbox falso para forçar falha do executor na 1ª tentativa.
        fs::remove_file(&fake_sandbox).unwrap();
        commit_and_submit(
            &mut rpc,
            &spawned.worktree,
            &worker_tok,
            "pub fn v() -> i32 { 1 }\n",
        )
        .await;

        wait_for_event(&daemon, "T-RETRY-OK", "checking").await;
        // Dá tempo à 1ª tentativa falhar e entrar na espera de 600 ms antes de restaurar.
        tokio::time::sleep(Duration::from_millis(150)).await;
        write_fake_sandbox(&fake_sandbox);

        let state = wait_for_status(
            &daemon,
            &TaskId::new("T-RETRY-OK").unwrap(),
            TaskStatus::Approved,
        )
        .await;
        assert_eq!(state.round, 1);
        assert_eq!(state.rounds_total, 1);
        assert!(marker.exists(), "check deveria ter rodado na 2ª tentativa");

        let events = list_task_events(&daemon, "T-RETRY-OK").await;
        assert!(events.iter().any(|e| e.event_type == "checks.passed"));
        assert!(!events.iter().any(|e| e.event_type == "checks.failed"));
        assert!(!events.iter().any(|e| e.event_type == "escalated"));

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout em checks_runner_error_retries_once_and_succeeds_on_second_attempt");
}

#[tokio::test]
async fn checks_runner_persistent_error_escalates_without_round_or_feedback() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let root = TempDir::new().unwrap();
        let data_dir = TempDir::new().unwrap();
        let home = root.path().join("home");
        let tmpdir = root.path().join("tmp");
        let repo = root.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        init_git_repo(&repo);

        let agent = write_tok_agent(root.path(), "agent.sh");
        let tok_out = root.path().join("tok.out");
        let marker = root.path().join("check-ran");
        let notify_out = root.path().join("notify.out");

        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = [\"/bin/sh\", \"-c\", \"printf '%s\\\\n%s\\\\n' \\\"$1\\\" \\\"$2\\\" > '{}'\", \"--\", \"{{title}}\", \"{{message}}\"]\non = [\"escalated\"]\n\n[policy]\nworker_sandbox = \"none\"\nchecks_network = \"deny\"\n\n[agents.agent_fake]\ncommand = {:?}\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\", \"TOK_OUT\"]\n",
                notify_out.display(),
                agent.display().to_string(),
            ),
        )
        .unwrap();
        git_in(&repo, &["add", "octryx.toml"]);
        git_in(&repo, &["commit", "--quiet", "-m", "config"]);

        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig {
                data_dir: data_dir.path().to_path_buf(),
                rebuild_projections: false,
            },
            workspace_octryx_binary(),
        )
        .await
        .unwrap();
        daemon
            .sessions()
            .set_checks_retry_override(Duration::from_millis(30));

        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let (_lead_tok, spawned, worker_tok) = spawn_lead_and_worker(
            &mut rpc,
            &repo,
            &home,
            &tmpdir,
            &tok_out,
            "lead-esc",
            serde_json::json!({
                "id": "T-CHK-ESC",
                "goal": "Escalar erro persistente do executor",
                "acceptance": ["escala sem gastar rodada"],
                "allowed_paths": ["src/**"],
                "checks": [format!("touch '{}'", marker.display())],
            }),
        )
        .await;

        commit_and_submit(
            &mut rpc,
            &spawned.worktree,
            &worker_tok,
            "pub fn v() -> i32 { 2 }\n",
        )
        .await;

        let state = wait_for_status(
            &daemon,
            &TaskId::new("T-CHK-ESC").unwrap(),
            TaskStatus::Escalated,
        )
        .await;
        assert_eq!(state.round, 1);
        assert_eq!(state.rounds_total, 1);
        assert!(!marker.exists());

        let events = list_task_events(&daemon, "T-CHK-ESC").await;
        assert!(!events.iter().any(|e| e.event_type == "checks.failed"));
        let escalated = events
            .iter()
            .find(|e| e.event_type == "escalated")
            .expect("evento escalated ausente");
        assert_eq!(escalated.payload["guardrail"], "checks_unavailable");
        let reason = escalated.payload["reason"].as_str().unwrap_or("");
        assert!(
            reason.contains("checks_network=deny") && reason.contains("worker_sandbox=none"),
            "motivo inesperado: {reason}"
        );
        assert!(!spawned.worktree.join(".octryx/feedback.md").exists());

        let worker_msgs = daemon
            .bus()
            .list(
                &SubjectFilter::parse(&format!("msgs.{}", spawned.session_id)).unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        assert!(
            worker_msgs.is_empty(),
            "worker não deveria receber feedback: {worker_msgs:?}"
        );

        let worker_info = daemon.sessions().get(&spawned.session_id).await.unwrap();
        assert!(
            !matches!(worker_info.state, SessionState::Exited { .. }),
            "sessão do worker deveria continuar viva: {:?}",
            worker_info.state
        );

        let lead_msgs = daemon
            .bus()
            .list(
                &SubjectFilter::parse("msgs.lead-esc").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        assert!(lead_msgs.iter().any(|e| {
            let body = e.event.payload["body"].as_str().unwrap_or("");
            body.contains("checks_unavailable") && body.contains("escalada")
        }));

        let notify_text = wait_for_file(&notify_out).await;
        assert!(
            notify_text.contains("T-CHK-ESC") && notify_text.contains("checks_unavailable"),
            "notificação inesperada: {notify_text}"
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout em checks_runner_persistent_error_escalates_without_round_or_feedback");
}

#[tokio::test]
async fn real_check_failures_still_spend_round() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let root = TempDir::new().unwrap();
        let data_dir = TempDir::new().unwrap();
        let home = root.path().join("home");
        let tmpdir = root.path().join("tmp");
        let repo = root.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        init_git_repo(&repo);

        let agent = write_tok_agent(root.path(), "agent.sh");
        let tok_out = root.path().join("tok.out");

        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[checks]\ntimeout_seconds = 1\n\n[policy]\nworker_sandbox = \"none\"\n\n[agents.agent_fake]\ncommand = {:?}\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\", \"TOK_OUT\"]\n",
                agent.display().to_string(),
            ),
        )
        .unwrap();
        git_in(&repo, &["add", "octryx.toml"]);
        git_in(&repo, &["commit", "--quiet", "-m", "config"]);

        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig {
                data_dir: data_dir.path().to_path_buf(),
                rebuild_projections: false,
            },
            workspace_octryx_binary(),
        )
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        fs::write(&tok_out, "").unwrap();
        let lead_resp = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "agent_fake",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-real-fail",
                    "env": env_with_temp(&home, &tmpdir, &tok_out),
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(lead_resp.get("error").is_none(), "{lead_resp:?}");
        let lead_tok = wait_for_file(&tok_out).await;

        for (id, check_cmd, expect_timeout) in [
            ("T-FAIL-EXIT", "echo boom >&2; exit 1", false),
            ("T-FAIL-MISSING", "comando_octryx_inexistente_xyz", false),
            ("T-FAIL-TIMEOUT", "sleep 5", true),
        ] {
            let path = format!("src/{id}.rs");
            let created = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({
                        "token": lead_tok,
                        "task": {
                            "id": id,
                            "goal": "Check que falha de verdade gasta rodada",
                            "acceptance": ["falha vira checks.failed"],
                            "allowed_paths": [path],
                            "checks": [check_cmd],
                        },
                    }),
                )
                .await;
            assert!(created.get("error").is_none(), "{id}: {created:?}");

            fs::write(&tok_out, "").unwrap();
            let spawn_resp = rpc
                .call(
                    METHOD_AGENT_SPAWN,
                    serde_json::json!({
                        "token": lead_tok,
                        "profile": "agent_fake",
                        "task_id": id,
                    }),
                )
                .await;
            assert!(spawn_resp.get("error").is_none(), "{id}: {spawn_resp:?}");
            let spawned: AgentSpawnResult =
                serde_json::from_value(spawn_resp["result"].clone()).unwrap();
            let worker_tok = wait_for_file(&tok_out).await;

            submit_file(
                &mut rpc,
                &spawned.worktree,
                &worker_tok,
                &path,
                &format!("// {id}\n"),
            )
            .await;

            let failed = wait_for_event(&daemon, id, "checks.failed").await;
            assert_eq!(failed.payload["results"][0]["timed_out"], expect_timeout, "{id}");
            let state = wait_for_status(
                &daemon,
                &TaskId::new(id).unwrap(),
                TaskStatus::InProgress,
            )
            .await;
            assert_eq!(state.round, 2, "{id} deveria estar na rodada 2");
            assert_eq!(state.rounds_total, 2, "{id}");
            assert!(spawned.worktree.join(".octryx/feedback.md").exists(), "{id}");
        }

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout em real_check_failures_still_spend_round");
}

#[tokio::test]
async fn resume_after_checks_unavailable_reruns_checks_or_falls_back() {
    tokio::time::timeout(Duration::from_secs(40), async {
        let root = TempDir::new().unwrap();
        let data_dir = TempDir::new().unwrap();
        let home = root.path().join("home");
        let tmpdir = root.path().join("tmp");
        let repo = root.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        init_git_repo(&repo);

        let agent = write_tok_agent(root.path(), "agent.sh");
        let fake_sandbox = root.path().join("fake-sandbox.sh");
        write_fake_sandbox(&fake_sandbox);
        let tok_out = root.path().join("tok.out");
        let marker = root.path().join("resume-check-ran");

        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\nchecks_network = \"allow\"\n\n[roles]\nreviewer = {{ profile = \"agent_fake\" }}\n\n[agents.agent_fake]\ncommand = {:?}\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\", \"TOK_OUT\"]\n",
                agent.display().to_string(),
            ),
        )
        .unwrap();
        git_in(&repo, &["add", "octryx.toml"]);
        git_in(&repo, &["commit", "--quiet", "-m", "config"]);

        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig {
                data_dir: data_dir.path().to_path_buf(),
                rebuild_projections: false,
            },
            workspace_octryx_binary(),
        )
        .await
        .unwrap();
        daemon
            .sessions()
            .set_sandbox_exec_path_for_test(Some(fake_sandbox.clone()));
        daemon
            .sessions()
            .set_reviewer_adapter_override(write_approving_reviewer(root.path()));
        daemon
            .sessions()
            .set_checks_retry_override(Duration::from_millis(20));

        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        // 1) Caso feliz: mesmo commit, worktree limpo e worker vivo -> refaz checks e revisão.
        let (lead_tok, spawned_ok, worker_tok_ok) = spawn_lead_and_worker(
            &mut rpc,
            &repo,
            &home,
            &tmpdir,
            &tok_out,
            "lead-res",
            serde_json::json!({
                "id": "T-RES-OK",
                "goal": "Retomar checks após checks_unavailable",
                "acceptance": ["refaz checks e aprova sem novo worker"],
                "allowed_paths": ["src/**"],
                "checks": [format!("touch '{}'", marker.display())],
            }),
        )
        .await;

        fs::remove_file(&fake_sandbox).unwrap();
        commit_and_submit(
            &mut rpc,
            &spawned_ok.worktree,
            &worker_tok_ok,
            "pub fn v() -> i32 { 10 }\n",
        )
        .await;
        wait_for_status(
            &daemon,
            &TaskId::new("T-RES-OK").unwrap(),
            TaskStatus::Escalated,
        )
        .await;
        assert!(!marker.exists());

        write_fake_sandbox(&fake_sandbox);
        let resumed = rpc
            .call(
                METHOD_TASK_RESUME,
                serde_json::json!({ "task_id": "T-RES-OK", "reason": "sandbox restaurado" }),
            )
            .await;
        assert!(resumed.get("error").is_none(), "{resumed:?}");

        let state = wait_for_status(
            &daemon,
            &TaskId::new("T-RES-OK").unwrap(),
            TaskStatus::Approved,
        )
        .await;
        assert_eq!(state.round, 1);
        assert_eq!(state.rounds_total, 1);
        assert!(marker.exists());

        let events = list_task_events(&daemon, "T-RES-OK").await;
        assert_eq!(
            events.iter().filter(|e| e.event_type == "checks_resumed").count(),
            1
        );
        assert!(!events.iter().any(|e| e.event_type == "resumed"));
        let spawned_events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("agents.*.spawned").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        assert_eq!(spawned_events.len(), 2, "não deveria subir novo worker");

        let lead_msgs = daemon
            .bus()
            .list(&SubjectFilter::parse("msgs.lead-res").unwrap(), Some(1), 50)
            .await
            .unwrap();
        assert!(lead_msgs.iter().any(|e| {
            let body = e.event.payload["body"].as_str().unwrap_or("");
            body.contains("checks") && body.contains("não suba worker")
        }));

        // 2) Fallback: worktree sujo -> retomada normal (resumed -> IN_PROGRESS).
        let create_dirty = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_tok,
                    "task": {
                        "id": "T-RES-DIRTY",
                        "goal": "Retomada normal com worktree sujo",
                        "acceptance": ["cai em resumed"],
                        "allowed_paths": ["src/lib.rs"],
                        "checks": ["true"],
                    }
                }),
            )
            .await;
        assert!(create_dirty.get("error").is_none(), "{create_dirty:?}");
        fs::write(&tok_out, "").unwrap();
        let spawn_dirty = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_tok,
                    "profile": "agent_fake",
                    "task_id": "T-RES-DIRTY",
                }),
            )
            .await;
        assert!(spawn_dirty.get("error").is_none(), "{spawn_dirty:?}");
        let spawned_dirty: AgentSpawnResult =
            serde_json::from_value(spawn_dirty["result"].clone()).unwrap();
        let worker_tok_dirty = wait_for_file(&tok_out).await;

        fs::remove_file(&fake_sandbox).unwrap();
        commit_and_submit(
            &mut rpc,
            &spawned_dirty.worktree,
            &worker_tok_dirty,
            "pub fn v() -> i32 { 20 }\n",
        )
        .await;
        wait_for_status(
            &daemon,
            &TaskId::new("T-RES-DIRTY").unwrap(),
            TaskStatus::Escalated,
        )
        .await;
        fs::write(spawned_dirty.worktree.join("src/lib.rs"), "// sujo\n").unwrap();
        write_fake_sandbox(&fake_sandbox);

        let res_dirty = rpc
            .call(
                METHOD_TASK_RESUME,
                serde_json::json!({ "task_id": "T-RES-DIRTY", "reason": "retomar sujo" }),
            )
            .await;
        assert!(res_dirty.get("error").is_none(), "{res_dirty:?}");
        let dirty_state = wait_for_status(
            &daemon,
            &TaskId::new("T-RES-DIRTY").unwrap(),
            TaskStatus::InProgress,
        )
        .await;
        assert_eq!(dirty_state.round, 1);
        let dirty_events = list_task_events(&daemon, "T-RES-DIRTY").await;
        assert!(dirty_events.iter().any(|e| e.event_type == "resumed"));
        assert!(!dirty_events.iter().any(|e| e.event_type == "checks_resumed"));

        // 3) Fallback: worker morto -> retomada normal (resumed -> IN_PROGRESS).
        let create_dead = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_tok,
                    "task": {
                        "id": "T-RES-DEAD",
                        "goal": "Retomada normal com worker morto",
                        "acceptance": ["cai em resumed"],
                        "allowed_paths": ["src/dead.rs"],
                        "checks": ["true"],
                    }
                }),
            )
            .await;
        assert!(create_dead.get("error").is_none(), "{create_dead:?}");
        fs::write(&tok_out, "").unwrap();
        let spawn_dead = rpc
            .call(
                METHOD_AGENT_SPAWN,
                serde_json::json!({
                    "token": lead_tok,
                    "profile": "agent_fake",
                    "task_id": "T-RES-DEAD",
                }),
            )
            .await;
        assert!(spawn_dead.get("error").is_none(), "{spawn_dead:?}");
        let spawned_dead: AgentSpawnResult =
            serde_json::from_value(spawn_dead["result"].clone()).unwrap();
        let worker_tok_dead = wait_for_file(&tok_out).await;

        fs::remove_file(&fake_sandbox).unwrap();
        submit_file(
            &mut rpc,
            &spawned_dead.worktree,
            &worker_tok_dead,
            "src/dead.rs",
            "pub fn v() -> i32 { 30 }\n",
        )
        .await;
        wait_for_status(
            &daemon,
            &TaskId::new("T-RES-DEAD").unwrap(),
            TaskStatus::Escalated,
        )
        .await;
        let kill_resp = rpc
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": spawned_dead.session_id, "grace_ms": 50 }),
            )
            .await;
        assert!(kill_resp.get("error").is_none(), "{kill_resp:?}");
        let dead_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < dead_deadline {
            if matches!(
                daemon
                    .sessions()
                    .get(&spawned_dead.session_id)
                    .await
                    .unwrap()
                    .state,
                SessionState::Exited { .. }
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        write_fake_sandbox(&fake_sandbox);

        let res_dead = rpc
            .call(
                METHOD_TASK_RESUME,
                serde_json::json!({ "task_id": "T-RES-DEAD", "reason": "retomar morto" }),
            )
            .await;
        assert!(res_dead.get("error").is_none(), "{res_dead:?}");
        wait_for_status(
            &daemon,
            &TaskId::new("T-RES-DEAD").unwrap(),
            TaskStatus::InProgress,
        )
        .await;
        let dead_events = list_task_events(&daemon, "T-RES-DEAD").await;
        assert!(dead_events.iter().any(|e| e.event_type == "resumed"));
        assert!(!dead_events.iter().any(|e| e.event_type == "checks_resumed"));

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout em resume_after_checks_unavailable_reruns_checks_or_falls_back");
}

#[tokio::test]
async fn base_ref_validation_on_task_create() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let root = TempDir::new().unwrap();
        let data_dir = TempDir::new().unwrap();
        let home = root.path().join("home");
        let tmpdir = root.path().join("tmp");
        let repo = root.path().join("repo");
        let plain_dir = root.path().join("plain");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        fs::create_dir_all(&plain_dir).unwrap();
        init_git_repo(&repo);
        git_in(&repo, &["branch", "trunk"]);

        let agent = write_tok_agent(root.path(), "agent.sh");
        let tok_out = root.path().join("tok.out");
        let config_toml = format!(
            "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"none\"\n\n[agents.agent_fake]\ncommand = {:?}\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\", \"TOK_OUT\"]\n",
            agent.display().to_string(),
        );
        fs::write(repo.join("octryx.toml"), &config_toml).unwrap();
        fs::write(plain_dir.join("octryx.toml"), &config_toml).unwrap();

        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig {
                data_dir: data_dir.path().to_path_buf(),
                rebuild_projections: false,
            },
            workspace_octryx_binary(),
        )
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;

        fs::write(&tok_out, "").unwrap();
        let lead_git = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "agent_fake",
                    "role": "lead",
                    "workdir": repo,
                    "session_id": "lead-git-ref",
                    "env": env_with_temp(&home, &tmpdir, &tok_out),
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(lead_git.get("error").is_none(), "{lead_git:?}");
        let lead_git_tok = wait_for_file(&tok_out).await;

        // Inválida / inexistente: recusada sem criar a task.
        for (id, bad_ref) in [
            ("T-REF-MISSING", "nao-existe"),
            ("T-REF-REMOTE", "origin/nao-existe"),
            ("T-REF-FLAG", "--all"),
        ] {
            let resp = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({
                        "token": lead_git_tok,
                        "task": {
                            "id": id,
                            "base_ref": bad_ref,
                            "goal": "g",
                            "acceptance": ["a"],
                            "allowed_paths": ["src/**"],
                        }
                    }),
                )
                .await;
            let msg = resp["error"]["message"].as_str().unwrap_or("");
            assert!(
                msg.contains("base_ref"),
                "{id} ({bad_ref}) deveria ser recusada com erro claro: {resp:?}"
            );
            assert!(
                daemon
                    .bus()
                    .get_task_state(&TaskId::new(id).unwrap())
                    .await
                    .unwrap()
                    .is_none(),
                "{id} não deveria ter sido criada"
            );
        }

        // Válidas e omitida: aceitas e criadas.
        for (id, base_ref) in [
            ("T-REF-HEAD", Some("HEAD")),
            ("T-REF-TRUNK", Some("trunk")),
            ("T-REF-OMITTED", None),
        ] {
            let mut task = serde_json::json!({
                "id": id,
                "goal": "g",
                "acceptance": ["a"],
                "allowed_paths": ["src/**"],
            });
            if let Some(base_ref) = base_ref {
                task["base_ref"] = base_ref.into();
            }
            let resp = rpc
                .call(
                    METHOD_AGENT_TASK_CREATE,
                    serde_json::json!({ "token": lead_git_tok, "task": task }),
                )
                .await;
            assert!(resp.get("error").is_none(), "{id}: {resp:?}");
            assert!(
                daemon
                    .bus()
                    .get_task_state(&TaskId::new(id).unwrap())
                    .await
                    .unwrap()
                    .is_some(),
                "{id} deveria existir"
            );
        }

        // Fora de repositório git: não valida base_ref explícito.
        fs::write(&tok_out, "").unwrap();
        let lead_plain = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "agent_fake",
                    "role": "lead",
                    "workdir": plain_dir,
                    "session_id": "lead-plain-ref",
                    "env": env_with_temp(&home, &tmpdir, &tok_out),
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(lead_plain.get("error").is_none(), "{lead_plain:?}");
        let lead_plain_tok = wait_for_file(&tok_out).await;

        let plain_resp = rpc
            .call(
                METHOD_AGENT_TASK_CREATE,
                serde_json::json!({
                    "token": lead_plain_tok,
                    "task": {
                        "id": "T-REF-NO-GIT",
                        "base_ref": "nao-existe",
                        "goal": "g",
                        "acceptance": ["a"],
                        "allowed_paths": ["src/**"],
                    }
                }),
            )
            .await;
        assert!(plain_resp.get("error").is_none(), "{plain_resp:?}");

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("timeout em base_ref_validation_on_task_create");
}

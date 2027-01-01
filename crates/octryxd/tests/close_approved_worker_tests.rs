use octryx_adapters::{
    Adapter, AdapterError, ClaudeAdapter, SessionSpec, SpawnPlan, StateDetector, VersionCheck,
};
use octryx_core::api::{AttachFrame, METHOD_SESSION_ATTACH};
use octryx_core::{SubjectFilter, TaskId, TaskStatus};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

struct FakeAdapter(PathBuf);

impl Adapter for FakeAdapter {
    fn id(&self) -> &str {
        "claude-code"
    }
    fn prepare(&self, _spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        Ok(SpawnPlan {
            program: self.0.display().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            files: Vec::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        ClaudeAdapter::new().detector(spec)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare("1.0.0", output)
    }
}

struct FakeApproveReviewer(PathBuf);

impl Adapter for FakeApproveReviewer {
    fn id(&self) -> &str {
        "fake-reviewer"
    }
    fn prepare(&self, _spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        Err(AdapterError::Unsupported {
            adapter: "fake-reviewer".into(),
            operation: "prepare".into(),
        })
    }
    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        ClaudeAdapter::new().detector(spec)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, _output: &str) -> VersionCheck {
        VersionCheck::not_applicable()
    }
    fn oneshot_plan(
        &self,
        _spec: &SessionSpec,
        _prompt: &str,
        _schema: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        Ok(SpawnPlan {
            program: self.0.display().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            files: Vec::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        Ok(stdout.trim().to_string())
    }
}

struct Rpc(
    BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
);

impl Rpc {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"jsonrpc":"2.0", "id":1, "method":method, "params":params});
        self.1
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }
}

async fn wait_token(path: &Path) -> String {
    for _ in 0..200 {
        if let Ok(s) = fs::read_to_string(path)
            && !s.is_empty()
        {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("token ausente em {}", path.display());
}

async fn hook(rpc: &mut Rpc, token: &str, event: &str, payload: Value) {
    rpc.call(
        "hook.report",
        json!({"token":token,"harness":"claude-code","event":event,"payload":payload}),
    )
    .await;
}

async fn attach_client(
    socket: &Path,
    session: &str,
) -> (
    BufReader<tokio::net::unix::OwnedReadHalf>,
    tokio::net::unix::OwnedWriteHalf,
) {
    let (r, mut w) = UnixStream::connect(socket).await.unwrap().into_split();
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": METHOD_SESSION_ATTACH,
        "params": { "session_id": session, "cols": 80, "rows": 24 }
    });
    w.write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut reader = BufReader::new(r);
    let mut answer = String::new();
    reader.read_line(&mut answer).await.unwrap();
    let resp: Value = serde_json::from_str(&answer).unwrap();
    assert!(resp.get("error").is_none(), "attach: {resp}");
    (reader, w)
}

async fn approve_task(
    daemon: &octryxd::DaemonHandle,
    worktree: &Path,
    home: &Path,
    worker_token: &str,
    rpc: &mut Rpc,
) {
    fs::write(worktree.join("base"), "entrega aprovada").unwrap();
    let ok = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@invalid",
            "commit",
            "-qam",
            "entrega",
        ])
        .current_dir(worktree)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .unwrap()
        .success();
    assert!(ok, "commit no worktree falhou");

    rpc.call(
        "task.signal",
        json!({"token": worker_token, "signal": {"kind": "submitted", "commit": "HEAD"}}),
    )
    .await;

    let task_id = TaskId::new("TASK-A").unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let st = daemon
                .bus()
                .get_task_state(&task_id)
                .await
                .unwrap()
                .unwrap();
            if st.status == TaskStatus::Approved {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    if res.is_err() {
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.TASK-A.>").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        panic!("task não chegou em APPROVED; eventos: {events:#?}");
    }
}

struct Harness {
    tmp: TempDir,
    repo: PathBuf,
    notified: PathBuf,
    daemon: octryxd::DaemonHandle,
    rpc: Rpc,
    lead_token: String,
    worker_id: String,
    worker_token: String,
    worktree: PathBuf,
    branch: String,
}

async fn setup_harness(
    close_after_minutes: Option<u32>,
    with_notifier: bool,
    timeout_override: Duration,
) -> Harness {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let data = tmp.path().join("data");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "base", "README.md"][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@invalid",
            "commit",
            "-qm",
            "initial",
        ][..],
    ] {
        if args[0] == "add" {
            fs::write(repo.join("base"), "base").unwrap();
            std::fs::write(
                repo.join("README.md"),
                include_str!("fixtures/project-guide.txt"),
            )
            .unwrap();
        }
        assert!(
            Command::new("git")
                .args(args)
                .env("HOME", tmp.path())
                .env("XDG_CONFIG_HOME", tmp.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );
    }

    let script = repo.join("fake.py");
    fs::write(
        &script,
        "#!/usr/bin/env python3\nimport os,time\nopen(os.environ['TOK_OUT'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])\ntime.sleep(30)\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let reviewer_script = tmp.path().join("reviewer.sh");
    fs::write(
        &reviewer_script,
        "#!/bin/sh\necho '{\"verdict\":\"approved\",\"summary\":\"ok\",\"items\":[]}'\n",
    )
    .unwrap();
    fs::set_permissions(&reviewer_script, fs::Permissions::from_mode(0o755)).unwrap();

    let notified = tmp.path().join("notified");
    let notify_section = if with_notifier {
        let notifier = tmp.path().join("notify.sh");
        fs::write(
            &notifier,
            format!("#!/bin/sh\necho \"$1 | $2\" >> '{}'\n", notified.display()),
        )
        .unwrap();
        fs::set_permissions(&notifier, fs::Permissions::from_mode(0o755)).unwrap();
        // Deixa `on` sem `approved` para verificar que o encerramento pós-aprovação não notifica o humano.
        format!(
            "[notify]\ncommand = [\"{}\", \"{{title}}\", \"{{message}}\"]\non = [\"escalated\", \"blocked\", \"hook_failure\", \"needs_attention\", \"reviewer_unavailable\"]\n",
            notifier.display()
        )
    } else {
        "[notify]\ncommand = []\n".to_string()
    };

    let run_section = match close_after_minutes {
        Some(m) => format!("[run]\nclose_approved_after_minutes = {m}\n"),
        None => String::new(),
    };

    fs::write(
        repo.join("octryx.toml"),
        format!(
            "{run_section}{notify_section}[policy]\nworker_sandbox = \"none\"\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOK_OUT\", \"HOME\"]\n",
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data,
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let fake_script = script.clone();
    daemon.sessions().set_profile_adapter_override(
        "claude",
        Arc::new(move || Box::new(FakeAdapter(fake_script.clone()))),
    );
    daemon
        .sessions()
        .set_reviewer_adapter_override(Arc::new(FakeApproveReviewer(reviewer_script)));
    daemon
        .sessions()
        .set_close_approved_after_override(timeout_override);
    daemon
        .sessions()
        .set_idle_worker_notice_override(Duration::from_secs(60));

    let stream = UnixStream::connect(daemon.socket_path()).await.unwrap();
    let (r, w) = stream.into_split();
    let mut rpc = Rpc(BufReader::new(r), w);
    // Pasta própria: no Linux, ao lado da pasta de dados o sandbox só libera o que já existe.
    fs::create_dir(tmp.path().join("out")).unwrap();
    let tok_out = tmp.path().join("out/tok_out");
    rpc.call(
        "session.spawn",
        json!({
            "profile": "claude",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-test",
            "env": {
                "PATH": std::env::var("PATH").unwrap_or_default(),
                "HOME": tmp.path(),
                "TOK_OUT": tok_out,
            },
            "cols": 80,
            "rows": 24,
        }),
    )
    .await;
    let lead_token = wait_token(&tok_out).await;

    rpc.call(
        "agent.task_create",
        json!({
            "token": lead_token,
            "task": {
                "id": "TASK-A",
                "goal": "teste encerramento",
                "acceptance": ["ok"],
                "allowed_paths": ["*"],
                "checks": [],
            }
        }),
    )
    .await;

    // Esvazia antes do spawn do worker (worker herda TOK_OUT do lead).
    fs::write(&tok_out, "").unwrap();
    let spawned = rpc
        .call(
            "agent.spawn",
            json!({
                "token": lead_token,
                "profile": "claude",
                "task_id": "TASK-A",
                "prompt": "executar TASK-A",
            }),
        )
        .await;
    let worker_id = spawned["session_id"].as_str().unwrap().to_string();
    let worktree = PathBuf::from(spawned["worktree"].as_str().unwrap());
    let branch = spawned["branch"].as_str().unwrap().to_string();
    let worker_token = wait_token(&tok_out).await;

    hook(
        &mut rpc,
        &worker_token,
        "SessionStart",
        json!({"source":"startup"}),
    )
    .await;
    hook(&mut rpc, &worker_token, "UserPromptSubmit", json!({})).await;

    Harness {
        tmp,
        repo,
        notified,
        daemon,
        rpc,
        lead_token,
        worker_id,
        worker_token,
        worktree,
        branch,
    }
}

async fn session_info(rpc: &mut Rpc, session_id: &str) -> Value {
    rpc.call("session.get", json!({"session_id": session_id}))
        .await
}

fn branch_exists(repo: &Path, branch: &str, home: &Path) -> bool {
    Command::new("git")
        .args(["rev-parse", "--verify", &format!("refs/heads/{branch}")])
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(repo)
        .output()
        .unwrap()
        .status
        .success()
}

async fn wait_for_exit(rpc: &mut Rpc, session_id: &str, timeout: Duration) -> Value {
    tokio::time::timeout(timeout, async {
        loop {
            let info = session_info(rpc, session_id).await;
            if info["state"]["state"] == "exited" {
                return info;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("sessão não encerrou dentro do prazo")
}

#[tokio::test]
async fn encerra_apos_prazo_mantem_worktree_e_branch_e_avisa_lead() {
    let mut h = setup_harness(None, true, Duration::from_millis(250)).await;
    approve_task(
        &h.daemon,
        &h.worktree,
        h.tmp.path(),
        &h.worker_token,
        &mut h.rpc,
    )
    .await;
    hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;

    let info = wait_for_exit(&mut h.rpc, &h.worker_id, Duration::from_secs(3)).await;
    assert_eq!(info["end_reason"], "task_approved", "{info}");
    assert!(h.worktree.exists(), "worktree deveria continuar existindo");
    assert!(
        branch_exists(&h.repo, &h.branch, h.tmp.path()),
        "branch '{}' deveria continuar existindo",
        h.branch
    );

    let exited_filter = SubjectFilter::parse(&format!("agents.{}.exited", h.worker_id)).unwrap();
    // O estado da sessão muda antes de o evento chegar ao log: espera por ele.
    let exited_events = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let events = h
                .daemon
                .bus()
                .list(&exited_filter, Some(1), 10)
                .await
                .unwrap();
            if !events.is_empty() {
                return events;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("evento exited não publicado");
    assert_eq!(exited_events.len(), 1);
    assert_eq!(exited_events[0].event.payload["reason"], "task_approved");

    let msgs_filter = SubjectFilter::parse("msgs.lead-test").unwrap();
    let found_msg = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let events = h
                .daemon
                .bus()
                .list(&msgs_filter, Some(1), 100)
                .await
                .unwrap();
            if events.iter().any(|ev| {
                ev.event.payload["body"].as_str().is_some_and(|b| {
                    b.contains(&h.worker_id)
                        && b.contains("TASK-A")
                        && b.contains("encerrado após aprovação")
                        && b.contains("branch")
                        && b.contains("worktree")
                })
            }) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or(false);
    assert!(found_msg, "lead deveria receber aviso do runtime");

    let notified = fs::read_to_string(&h.notified).unwrap_or_default();
    assert!(
        notified.is_empty(),
        "não deveria notificar o humano, mas gravou: {notified}"
    );

    h.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn zero_nao_encerra() {
    let mut h = setup_harness(Some(0), false, Duration::from_millis(150)).await;
    approve_task(
        &h.daemon,
        &h.worktree,
        h.tmp.path(),
        &h.worker_token,
        &mut h.rpc,
    )
    .await;
    hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;

    tokio::time::sleep(Duration::from_millis(600)).await;
    let info = session_info(&mut h.rpc, &h.worker_id).await;
    assert_ne!(info["state"]["state"], "exited", "{info}");

    h.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn terminal_conectado_nao_encerra_e_encerra_ao_desconectar() {
    let mut h = setup_harness(None, false, Duration::from_millis(250)).await;
    let (reader, mut writer) = attach_client(h.daemon.socket_path(), &h.worker_id).await;

    approve_task(
        &h.daemon,
        &h.worktree,
        h.tmp.path(),
        &h.worker_token,
        &mut h.rpc,
    )
    .await;
    hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;

    tokio::time::sleep(Duration::from_millis(700)).await;
    let info = session_info(&mut h.rpc, &h.worker_id).await;
    assert_ne!(
        info["state"]["state"], "exited",
        "não deve encerrar conectado: {info}"
    );
    assert!(info["attached_clients"].as_u64().unwrap_or(0) > 0, "{info}");

    let _ = writer.write_all(&AttachFrame::Detach.encode()).await;
    let _ = writer.flush().await;
    drop(writer);
    drop(reader);

    let info = wait_for_exit(&mut h.rpc, &h.worker_id, Duration::from_secs(3)).await;
    assert_eq!(info["end_reason"], "task_approved", "{info}");

    h.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn mensagem_nova_do_lead_adia_encerramento() {
    let mut h = setup_harness(None, false, Duration::from_millis(500)).await;
    approve_task(
        &h.daemon,
        &h.worktree,
        h.tmp.path(),
        &h.worker_token,
        &mut h.rpc,
    )
    .await;
    hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;

    tokio::time::sleep(Duration::from_millis(250)).await;
    h.rpc
        .call(
            "msg.send",
            json!({
                "token": h.lead_token,
                "to": h.worker_id,
                "kind": "info",
                "body": "ainda preciso de uma conferência",
            }),
        )
        .await;

    tokio::time::sleep(Duration::from_millis(380)).await;
    let info = session_info(&mut h.rpc, &h.worker_id).await;
    assert_ne!(
        info["state"]["state"], "exited",
        "mensagem nova do lead deveria adiar o encerramento: {info}"
    );

    let info = wait_for_exit(&mut h.rpc, &h.worker_id, Duration::from_secs(3)).await;
    assert_eq!(info["end_reason"], "task_approved", "{info}");

    h.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn task_em_andamento_nao_encerra() {
    let mut h = setup_harness(None, false, Duration::from_millis(200)).await;
    hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;

    tokio::time::sleep(Duration::from_millis(650)).await;
    let info = session_info(&mut h.rpc, &h.worker_id).await;
    assert_ne!(info["state"]["state"], "exited", "{info}");

    h.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn busy_e_needs_attention_nao_encerram_apos_aprovacao() {
    let mut h = setup_harness(None, false, Duration::from_millis(250)).await;
    approve_task(
        &h.daemon,
        &h.worktree,
        h.tmp.path(),
        &h.worker_token,
        &mut h.rpc,
    )
    .await;

    tokio::time::sleep(Duration::from_millis(550)).await;
    let info = session_info(&mut h.rpc, &h.worker_id).await;
    assert_ne!(info["state"]["state"], "exited", "busy não encerra: {info}");

    hook(
        &mut h.rpc,
        &h.worker_token,
        "Notification",
        json!({"notification_type": "permission_prompt"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(550)).await;
    let info = session_info(&mut h.rpc, &h.worker_id).await;
    assert_ne!(
        info["state"]["state"], "exited",
        "needs_attention não encerra: {info}"
    );

    hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;
    let info = wait_for_exit(&mut h.rpc, &h.worker_id, Duration::from_secs(3)).await;
    assert_eq!(info["end_reason"], "task_approved", "{info}");

    h.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn end_only_cleans_approved_delivery_after_integration() {
    for case in ["unique", "integrated", "changed", "ignored"] {
        let mut h = setup_harness(None, false, Duration::from_millis(150)).await;
        approve_task(
            &h.daemon,
            &h.worktree,
            h.tmp.path(),
            &h.worker_token,
            &mut h.rpc,
        )
        .await;
        hook(&mut h.rpc, &h.worker_token, "Stop", json!({})).await;
        wait_for_exit(&mut h.rpc, &h.worker_id, Duration::from_secs(4)).await;
        if case == "changed" {
            assert!(
                Command::new("git")
                    .args([
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@invalid",
                        "commit",
                        "--allow-empty",
                        "-qm",
                        "after approval"
                    ])
                    .current_dir(&h.worktree)
                    .env("HOME", h.tmp.path())
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("XDG_CONFIG_HOME", h.tmp.path())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        if case == "ignored" {
            fs::write(h.worktree.join(".octryx/notes.txt"), "keep").unwrap();
        }
        if case != "unique" {
            assert!(
                Command::new("git")
                    .args(["merge", "--ff-only", &h.branch])
                    .current_dir(&h.repo)
                    .env("HOME", h.tmp.path())
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("XDG_CONFIG_HOME", h.tmp.path())
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let preview = h.rpc.call("clean.list", json!({})).await;
        assert_eq!(preview["entries"][0]["task_id"], "TASK-A", "{preview}");
        assert_eq!(preview["entries"][0]["removable"], false);
        assert!(h.worktree.is_dir());
        let result = h.rpc.call("run.end", json!({"token":h.lead_token})).await;
        assert_eq!(
            result["cleanup"]["removed"].as_array().unwrap().len(),
            usize::from(case == "integrated"),
            "{result}"
        );
        assert_eq!(h.worktree.exists(), case != "integrated");
        if case == "changed" {
            assert!(
                result["cleanup"]["kept"][0]["reasons"]
                    .to_string()
                    .contains("HEAD"),
                "{result}"
            );
        }
        if case == "ignored" {
            assert_eq!(
                fs::read_to_string(h.worktree.join(".octryx/notes.txt")).unwrap(),
                "keep"
            );
        }
        assert!(branch_exists(&h.repo, &h.branch, h.tmp.path()));
        assert!(h.repo.join("base").is_file());
        h.daemon.shutdown().await.unwrap();
    }
}

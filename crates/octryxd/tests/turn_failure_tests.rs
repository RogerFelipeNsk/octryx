use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use octryx_adapters::{
    Adapter, AdapterError, ClaudeAdapter, SessionSpec, SpawnPlan, StateDetector, VersionCheck,
};
use octryx_core::{Participant, SessionId, SubjectFilter, TaskId, TaskStatus};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::{Value, json};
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
            env: Default::default(),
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
        tokio::time::timeout(Duration::from_secs(5), self.0.read_line(&mut line))
            .await
            .expect("timeout RPC")
            .unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
}

async fn wait_token(path: &Path) -> String {
    for _ in 0..250 {
        if let Ok(s) = fs::read_to_string(path)
            && !s.is_empty()
        {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("token ausente em {}", path.display());
}

async fn hook(rpc: &mut Rpc, token: &str, event: &str, payload: Value) -> Value {
    rpc.call(
        "hook.report",
        json!({"token":token,"harness":"claude-code","event":event,"payload":payload}),
    )
    .await
}

fn init_repo(repo: &Path, home: &Path) {
    fs::create_dir_all(repo).unwrap();
    fs::write(repo.join("base"), "base").unwrap();
    std::fs::write(
        repo.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();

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
        let status = Command::new("git")
            .args(args)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .current_dir(repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} falhou");
    }
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

async fn setup(
    notify_enabled: bool,
) -> (TempDir, PathBuf, PathBuf, PathBuf, octryxd::DaemonHandle) {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let data = tmp.path().join("data");
    init_repo(&repo, tmp.path());

    let fake = repo.join("fake.py");
    write_exec(
        &fake,
        "#!/usr/bin/env python3\nimport os,time\nopen(os.environ['TOK_OUT'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])\ntime.sleep(60)\n",
    );

    let notified = tmp.path().join("notified.log");
    let notify_section = if notify_enabled {
        let notifier = tmp.path().join("notify.py");
        write_exec(
            &notifier,
            &format!(
                "#!/usr/bin/env python3\nimport json,sys\nopen('{}', 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n",
                notified.display()
            ),
        );
        format!(
            "[notify]\ncommand = [\"{}\", \"{{title}}\", \"{{message}}\"]\n",
            notifier.display()
        )
    } else {
        "[notify]\ncommand = []\n".to_string()
    };

    fs::write(
        repo.join("octryx.toml"),
        format!(
            "{notify_section}[policy]\nworker_sandbox = \"none\"\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOK_OUT\", \"HOME\"]\n",
            fake.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data,
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let fake_clone = fake.clone();
    daemon.sessions().set_profile_adapter_override(
        "claude",
        Arc::new(move || Box::new(FakeAdapter(fake_clone.clone()))),
    );
    // Pasta própria: no Linux, ao lado da pasta de dados o sandbox só libera o que já existe.
    fs::create_dir(tmp.path().join("out")).unwrap();
    let tok_out = tmp.path().join("out/tok_out");
    (tmp, repo, tok_out, notified, daemon)
}

async fn connect_rpc(socket: &Path) -> Rpc {
    let (r, w) = UnixStream::connect(socket).await.unwrap().into_split();
    Rpc(BufReader::new(r), w)
}

fn read_notifications(path: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn wait_notifications(path: &Path, expected: usize) -> Vec<Vec<String>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let notices = read_notifications(path);
        if notices.len() >= expected {
            return notices;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timeout aguardando {expected} notificações em {}: {notices:?}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test]
async fn lead_stop_failure_notifies_once_sets_warning_and_stop_clears() {
    let (tmp, repo, tok_out, notified, daemon) = setup(true).await;
    let mut rpc = connect_rpc(daemon.socket_path()).await;

    rpc.call(
        "session.spawn",
        json!({
            "profile": "claude",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-sf",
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
    let lead = wait_token(&tok_out).await;

    hook(&mut rpc, &lead, "SessionStart", json!({"source":"startup"})).await;
    hook(&mut rpc, &lead, "UserPromptSubmit", json!({})).await;

    let long_msg = format!("Limite atingido, volta às 17h {}", "é".repeat(320));
    hook(
        &mut rpc,
        &lead,
        "StopFailure",
        json!({
            "error": "rate_limit",
            "error_details": "429 Too Many Requests",
            "last_assistant_message": long_msg,
        }),
    )
    .await;

    // Mesmo tipo antes de um `Stop`: não deve repetir evento nem notificação.
    hook(
        &mut rpc,
        &lead,
        "StopFailure",
        json!({
            "error": "rate_limit",
            "last_assistant_message": "repetido",
        }),
    )
    .await;

    let notices = wait_notifications(&notified, 1).await;
    assert_eq!(notices.len(), 1, "{notices:?}");

    let sessions = rpc.call("session.list", json!({})).await;
    let info = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == "lead-sf")
        .unwrap();
    assert_eq!(info["state"]["state"], "idle");
    let warning = info["warning"].as_str().expect("warning preenchido");
    assert!(warning.contains("rate_limit"), "{warning}");
    assert!(warning.contains("volta às 17h"), "{warning}");

    let events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("agents.lead-sf.turn_failed").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.source, Participant::Core);
    assert_eq!(events[0].event.payload["error"], "rate_limit");
    assert_eq!(events[0].event.payload["harness"], "claude-code");
    let detail = events[0].event.payload["detail"].as_str().unwrap();
    assert_eq!(detail.chars().count(), 300, "{detail}");
    assert!(detail.ends_with("..."), "{detail}");
    let body = &notices[0][1];
    assert!(body.contains("lead"), "{body}");
    assert!(body.contains("parou"), "{body}");
    assert!(body.contains("rate_limit"), "{body}");
    assert!(body.contains("volta às 17h"), "{body}");

    // Tipo diferente antes de `Stop` gera um aviso próprio; `rate_limit` continua bloqueado.
    hook(&mut rpc, &lead, "StopFailure", json!({})).await;
    hook(
        &mut rpc,
        &lead,
        "StopFailure",
        json!({"error": "rate_limit"}),
    )
    .await;
    assert_eq!(wait_notifications(&notified, 2).await.len(), 2);
    let events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("agents.lead-sf.turn_failed").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].event.payload["error"], "unknown");
    assert_eq!(events[1].event.payload["detail"], "");
    assert_eq!(read_notifications(&notified).len(), 2);

    // `Stop` limpa `warning` (memória e projeção SQLite) e reabilita aviso futuro.
    hook(&mut rpc, &lead, "Stop", json!({})).await;
    let sessions = rpc.call("session.list", json!({})).await;
    let info = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == "lead-sf")
        .unwrap();
    assert!(info.get("warning").is_none(), "{info:?}");
    let projected = daemon
        .bus()
        .get_session(&SessionId::new("lead-sf").unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(projected.warning.is_none(), "{projected:?}");

    hook(
        &mut rpc,
        &lead,
        "StopFailure",
        json!({"error": "rate_limit"}),
    )
    .await;
    assert_eq!(wait_notifications(&notified, 3).await.len(), 3);
    let events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("agents.lead-sf.turn_failed").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 3);
    assert_eq!(read_notifications(&notified).len(), 3);
    hook(&mut rpc, &lead,"StopFailure",json!({
        "error":"invalid_request",
        "last_assistant_message":"Could not refresh your login: can't save to the Keychain · untrusted-tail"
    })).await;
    let notices = wait_notifications(&notified, 4).await;
    assert!(notices[3][1].contains("claude auth login"));
    assert!(notices[3][1].contains("sandbox"));
    assert!(notices[3][1].contains("claude doctor"));
    assert!(!notices[3][1].contains("untrusted-tail"));
    let report = rpc.call("doctor.permissions", json!({})).await;
    assert_eq!(report["signals"]["claude_keychain"], 1);
    assert!(!report.to_string().contains("untrusted-tail"));

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn worker_stop_failure_notifies_lead_and_suppresses_idle_warning() {
    let (tmp, repo, tok_out, notified, daemon) = setup(true).await;
    daemon
        .sessions()
        .set_idle_worker_notice_override(Duration::from_millis(400));
    let mut rpc = connect_rpc(daemon.socket_path()).await;

    rpc.call(
        "session.spawn",
        json!({
            "profile": "claude",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-w",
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
    let lead = wait_token(&tok_out).await;
    rpc.call(
        "agent.task_create",
        json!({
            "token": lead,
            "task": {
                "id": "TASK-SF",
                "goal": "testar stop failure",
                "acceptance": ["ok"],
                "allowed_paths": ["*"],
                "checks": []
            }
        }),
    )
    .await;

    fs::write(&tok_out, "").unwrap();
    let spawned = rpc
        .call(
            "agent.spawn",
            json!({"token": lead, "profile": "claude", "task_id": "TASK-SF"}),
        )
        .await;
    let worker_id = spawned["session_id"].as_str().unwrap().to_string();
    let worker = wait_token(&tok_out).await;

    hook(
        &mut rpc,
        &worker,
        "SessionStart",
        json!({"source":"startup"}),
    )
    .await;
    hook(&mut rpc, &worker, "UserPromptSubmit", json!({})).await;
    hook(
        &mut rpc,
        &worker,
        "StopFailure",
        json!({
            "error": "authentication_failed",
            "last_assistant_message": "token expirado",
        }),
    )
    .await;
    hook(
        &mut rpc,
        &worker,
        "StopFailure",
        json!({"error": "authentication_failed"}),
    )
    .await;

    // Aguarda além do `idle_worker_notice_override` para garantir que nenhum segundo aviso saia.
    tokio::time::sleep(Duration::from_millis(900)).await;

    let notices = read_notifications(&notified);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0][1].contains("worker"), "{notices:?}");
    assert!(notices[0][1].contains("parou"), "{notices:?}");
    assert!(
        notices[0][1].contains("authentication_failed"),
        "{notices:?}"
    );
    assert!(notices[0][1].contains("token expirado"), "{notices:?}");

    let msgs = daemon
        .bus()
        .list(&SubjectFilter::parse("msgs.lead-w").unwrap(), Some(1), 50)
        .await
        .unwrap();
    let failure_msgs: Vec<_> = msgs
        .iter()
        .filter(|e| {
            e.event.source == Participant::Core
                && e.event.payload["body"]
                    .as_str()
                    .is_some_and(|b| b.contains("authentication_failed"))
        })
        .collect();
    assert_eq!(failure_msgs.len(), 1, "{msgs:?}");
    let idle_msgs: Vec<_> = msgs
        .iter()
        .filter(|e| {
            e.event.payload["body"]
                .as_str()
                .is_some_and(|b| b.contains("em estado idle há"))
        })
        .collect();
    assert!(idle_msgs.is_empty(), "{idle_msgs:?}");

    let sessions = rpc.call("session.list", json!({})).await;
    let info = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == worker_id.as_str())
        .unwrap();
    assert_eq!(info["state"]["state"], "idle");
    assert!(
        info["warning"]
            .as_str()
            .is_some_and(|w| w.contains("authentication_failed")),
        "{info:?}"
    );

    hook(&mut rpc, &worker, "Stop", json!({})).await;
    let sessions = rpc.call("session.list", json!({})).await;
    let info = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["session_id"] == worker_id.as_str())
        .unwrap();
    assert!(info.get("warning").is_none(), "{info:?}");

    daemon
        .sessions()
        .set_approval_timeout_override(Duration::from_millis(150));
    for _ in 0..2 {
        hook(
            &mut rpc,
            &worker,
            "PreToolUse",
            json!({"tool_name":"Bash","tool_input":{"command":"git branch -D private-name"}}),
        )
        .await;
    }
    let alerts = wait_notifications(&notified, 2).await;
    assert!(alerts[1][1].contains("octryx approvals"));
    assert!(!alerts[1][1].contains("private-name"));
    let msgs = daemon
        .bus()
        .list(&SubjectFilter::parse("msgs.lead-w").unwrap(), Some(1), 50)
        .await
        .unwrap();
    let alerts: Vec<_> = msgs
        .iter()
        .filter_map(|e| e.event.payload["body"].as_str())
        .filter(|body| body.contains("aguarda aprovação humana"))
        .collect();
    assert_eq!(alerts.len(), 1);
    assert!(!alerts[0].contains("private-name"));
    let report = rpc.call("doctor.permissions", json!({})).await;
    assert_eq!(report["signals"]["requested"], 1);
    assert_eq!(report["signals"]["expired"], 1);

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn worker_stop_failure_still_auto_submits_existing_commit() {
    let (tmp, repo, tok_out, _notified, daemon) = setup(false).await;
    daemon
        .sessions()
        .set_idle_worker_notice_override(Duration::from_millis(400));
    let mut rpc = connect_rpc(daemon.socket_path()).await;

    rpc.call(
        "session.spawn",
        json!({
            "profile": "claude",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-as",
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
    let lead = wait_token(&tok_out).await;
    rpc.call(
        "agent.task_create",
        json!({
            "token": lead,
            "task": {
                "id": "TASK-AS",
                "goal": "entrega automática após StopFailure",
                "acceptance": ["ok"],
                "allowed_paths": ["*"],
                "checks": []
            }
        }),
    )
    .await;

    fs::write(&tok_out, "").unwrap();
    let spawned = rpc
        .call(
            "agent.spawn",
            json!({"token": lead, "profile": "claude", "task_id": "TASK-AS"}),
        )
        .await;
    let worktree = Path::new(spawned["worktree"].as_str().unwrap());
    let worker = wait_token(&tok_out).await;

    hook(
        &mut rpc,
        &worker,
        "SessionStart",
        json!({"source":"startup"}),
    )
    .await;
    hook(&mut rpc, &worker, "UserPromptSubmit", json!({})).await;

    // Faz commit no worktree antes do StopFailure.
    fs::write(worktree.join("base"), "feito").unwrap();
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@invalid",
            "commit",
            "-qam",
            "trabalho pronto",
        ])
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .current_dir(worktree)
        .status()
        .unwrap();
    assert!(status.success());

    hook(
        &mut rpc,
        &worker,
        "StopFailure",
        json!({"error": "rate_limit"}),
    )
    .await;

    let task_id = TaskId::new("TASK-AS").unwrap();
    tokio::time::timeout(Duration::from_secs(7), async {
        loop {
            let state = daemon
                .bus()
                .get_task_state(&task_id)
                .await
                .unwrap()
                .unwrap();
            if state.status != TaskStatus::InProgress {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("commit já feito deveria ser entregue automaticamente após StopFailure");

    let msgs = daemon
        .bus()
        .list(&SubjectFilter::parse("msgs.lead-as").unwrap(), Some(1), 50)
        .await
        .unwrap();
    assert!(
        !msgs.iter().any(|e| {
            e.event.payload["body"]
                .as_str()
                .is_some_and(|b| b.contains("em estado idle há"))
        }),
        "não deveria avisar ociosidade após StopFailure: {msgs:?}"
    );

    daemon.shutdown().await.unwrap();
}

async fn kiro_exit_case(commit: bool, expire: bool, restart: bool) {
    let (tmp, repo, tok_out, _, mut daemon) = setup(false).await;
    let fake = repo.join("fake-kiro");
    write_exec(
        &fake,
        r#"#!/bin/sh
printf 'working'
while [ ! -f ready ]; do sleep 0.04; done
printf '\033]7501;state=bloc'
sleep 0.04
printf 'ked:kind=permission\007'
while [ ! -f answer ]; do sleep 0.04; done
printf '\033]7501;state=working\007'
sleep 0.1
exit 0
"#,
    );
    let config = repo.join("octryx.toml");
    let mut toml = fs::read_to_string(&config)
        .unwrap()
        .replace("worker_sandbox = \"none\"", "worker_sandbox = \"os\"");
    toml.push_str(&format!(
        "\n[agents.kiro]\ncommand=\"{}\"\nadapter=\"kiro\"\nenv_allow=[\"HOME\",\"PATH\"]\n",
        fake.display()
    ));
    toml.push_str("\n[pause]\ngrace_seconds = 1\n");
    fs::write(config, toml).unwrap();
    daemon
        .sessions()
        .set_attention_notice_override(Duration::from_millis(100), Duration::from_secs(30));
    let mut rpc = connect_rpc(daemon.socket_path()).await;
    rpc.call("session.spawn",json!({"profile":"claude","role":"lead","workdir":repo,"session_id":"lead-k","env":{"HOME":tmp.path(),"TOK_OUT":tok_out,"PATH":std::env::var("PATH").unwrap()},"cols":80,"rows":24})).await;
    let lead = wait_token(&tok_out).await;
    rpc.call("agent.task_create",json!({"token":lead,"task":{"id":"TASK-K","goal":"test","acceptance":["ok"],"allowed_paths":["*"],"checks":["sleep 1 && exit 1"]}})).await;
    let spawned = rpc
        .call(
            "agent.spawn",
            json!({"token":lead,"profile":"kiro","task_id":"TASK-K"}),
        )
        .await;
    let work = Path::new(spawned["worktree"].as_str().unwrap());
    let id = TaskId::new("TASK-K").unwrap();
    if commit {
        fs::write(work.join("base"), "change").unwrap();
        assert!(
            Command::new("git")
                .args([
                    "-c",
                    "user.name=T",
                    "-c",
                    "user.email=t@invalid",
                    "-c",
                    "core.hooksPath=/dev/null",
                    "commit",
                    "-qam",
                    "test"
                ])
                .current_dir(work)
                .env("HOME", tmp.path())
                .status()
                .unwrap()
                .success()
        );
    }
    let sid = SessionId::new(spawned["session_id"].as_str().unwrap()).unwrap();
    let wait = async |expected| {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if daemon
                    .bus()
                    .get_session(&sid)
                    .await
                    .unwrap()
                    .is_some_and(|s| s.state == expected)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap()
    };
    wait(octryx_core::SessionState::Busy).await;
    // Aguarde o primeiro byte do PTY antes de simular um único intervalo de
    // silêncio. O custo real de iniciar sh/sleep no runner não é sinal do Kiro.
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let metrics = daemon.sessions().metrics(&sid).await.unwrap();
            if metrics
                .timing
                .as_ref()
                .is_some_and(|m| m["last_pty_ms"].is_number())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::task::yield_now().await;
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(31)).await;
    tokio::time::resume();
    let silence = SubjectFilter::parse(&format!("agents.{sid}.kiro_silence")).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while daemon
            .bus()
            .list(&silence, Some(1), 10)
            .await
            .unwrap()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("ausência de sinal deveria ser visível antes da permissão");
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(31)).await;
    tokio::time::resume();
    fs::write(work.join("ready"), "").unwrap();
    wait(octryx_core::SessionState::NeedsAttention).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    if expire {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(86401)).await;
        tokio::time::resume();
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if daemon
                    .bus()
                    .get_session(&sid)
                    .await
                    .unwrap()
                    .is_some_and(|info| info.end_reason.as_deref() == Some("terminal_timeout"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    } else {
        fs::write(work.join("answer"), "").unwrap();
        wait(octryx_core::SessionState::Exited { code: Some(0) }).await;
    }
    if commit {
        tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                if daemon
                    .bus()
                    .get_task_state(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .status
                    == TaskStatus::Blocked
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("feedback não pode reabrir a rodada sem worker");
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let msgs = daemon
                    .bus()
                    .list(&SubjectFilter::parse("msgs.lead-k").unwrap(), Some(1), 50)
                    .await
                    .unwrap();
                if msgs.iter().any(|e| {
                    e.event.payload["body"]
                        .as_str()
                        .is_some_and(|b| b.contains("sem worker ativo"))
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .unwrap();
    }
    let state = daemon.bus().get_task_state(&id).await.unwrap().unwrap();
    let messages = daemon
        .bus()
        .list(&SubjectFilter::parse("msgs.lead-k").unwrap(), Some(1), 50)
        .await
        .unwrap();
    let count = |needle: &str| {
        messages
            .iter()
            .filter(|e| {
                e.event.payload["body"]
                    .as_str()
                    .is_some_and(|b| b.contains(needle))
            })
            .count()
    };
    let submitted = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.TASK-K.submitted").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap()
        .len();
    assert!(work.join("base").exists());
    if !commit {
        assert_eq!(count("Branch octryx/"), 1);
        rpc.call("task.resume", json!({"task_id":"TASK-K","reason":"human"}))
            .await;
        assert_eq!(
            daemon
                .bus()
                .get_task_state(&id)
                .await
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::InProgress
        );
        assert_eq!(daemon.bus().list_sessions(false).await.unwrap().len(), 1);
    }
    let signals = daemon
        .bus()
        .list(
            &SubjectFilter::parse(&format!("agents.{sid}.kiro_silence")).unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(signals.len(), 1);
    let snapshot = &signals[0].event.payload;
    assert!(
        snapshot["pty_age_ms"]
            .as_u64()
            .is_some_and(|ms| ms >= 30_000)
    );
    assert!(snapshot["retry_reason"].is_null());
    assert_eq!(snapshot.as_object().unwrap().len(), 5);
    if !commit && !expire {
        // A tarefa foi retomada pelo humano, mas nenhum worker foi escolhido.
        // Uma nova retomada da run deve reconciliar a atribuição antiga.
        rpc.call(
            "run.pause",
            json!({"run_id":"run-lead-k","reason":"user_pause"}),
        )
        .await;
        let status = rpc
            .call("run.progress", json!({"run_id":"run-lead-k"}))
            .await;
        assert_eq!(status["status"], "PAUSED");
        let report = rpc
            .call("run.inspect", json!({"run_id":"run-lead-k"}))
            .await;
        assert_eq!(report["checkpoint"], true);
        assert!(
            report["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["id"] == "TASK-K" && t["orphan"] == false)
        );
        assert!(!report.to_string().contains("sleep 1"));
        let phases = daemon
            .bus()
            .list(
                &SubjectFilter::parse("runs.run-lead-k.pause_timing").unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap();
        assert_eq!(phases.len(), 1);
        let timing = &phases[0].event.payload;
        for key in [
            "prepare_ms",
            "wait_ms",
            "stop_ms",
            "checkpoint_ms",
            "handoffs",
            "reviews",
        ] {
            assert!(timing[key].is_u64());
        }
        assert!(timing["grace_expired"].is_boolean());
        assert_eq!(timing.as_object().unwrap().len(), 7);
        if restart {
            assert_eq!(
                rpc.call("system.stop_idle", json!({})).await["stopping"],
                true
            );
            drop(rpc);
            tokio::time::timeout(Duration::from_secs(5), daemon.wait())
                .await
                .unwrap()
                .unwrap();
            daemon = start_daemon(DaemonConfig {
                data_dir: tmp.path().join("data"),
                rebuild_projections: true,
            })
            .await
            .unwrap();
            let fake = repo.join("fake.py");
            daemon.sessions().set_profile_adapter_override(
                "claude",
                Arc::new(move || Box::new(FakeAdapter(fake.clone()))),
            );
            rpc = connect_rpc(daemon.socket_path()).await;
            let checkpoint = rpc.call("run.get", json!({"run_id":"run-lead-k"})).await;
            assert_eq!(checkpoint["status"], "PAUSED");
            assert!(checkpoint["manifest"].is_object());
            assert!(work.join("base").exists());
        }
        let resumed=rpc.call("run.resume",json!({"run_id":"run-lead-k","env":{"HOME":tmp.path(),"TOK_OUT":tok_out,"PATH":std::env::var("PATH").unwrap()},"cols":80,"rows":24})).await;
        assert_eq!(
            daemon
                .bus()
                .get_task_state(&id)
                .await
                .unwrap()
                .unwrap()
                .status,
            TaskStatus::Blocked
        );
        assert_eq!(resumed["sessions"].as_array().unwrap().len(), 1);
        let lead = resumed["lead_session_id"].as_str().unwrap();
        let notices = daemon
            .bus()
            .list(
                &SubjectFilter::parse(&format!("msgs.{lead}")).unwrap(),
                Some(1),
                100,
            )
            .await
            .unwrap();
        assert_eq!(
            notices
                .iter()
                .filter(|e| e.event.payload["body"]
                    .as_str()
                    .is_some_and(|b| b.contains("sem worker na retomada")))
                .count(),
            1
        );
    }
    daemon.shutdown().await.unwrap();
    if commit {
        assert_eq!(submitted, 1);
        assert_eq!(count("sem entrega"), 0);
        assert_eq!(count("sem worker ativo"), 1);
    } else {
        assert_eq!(state.status, TaskStatus::Blocked);
        assert_eq!(submitted, 0);
        assert_eq!(count("sem entrega"), 1);
        assert_eq!(count("octryx task resume TASK-K"), 1);
    }
    assert_eq!(count("sem sinal"), 1);
    assert_eq!(count("restantes"), 1);
}

#[tokio::test]
async fn kiro_exit_without_delivery_blocks_once() {
    kiro_exit_case(false, false, false).await
}
#[tokio::test]
async fn kiro_exit_racing_pending_submission_delivers_once() {
    kiro_exit_case(true, false, false).await
}

#[tokio::test]
async fn kiro_exit_terminal_budget_expires_without_grant() {
    kiro_exit_case(false, true, false).await
}

#[tokio::test]
async fn kiro_exit_recovery_after_idle_restart_rebuilds_checkpoint() {
    kiro_exit_case(false, false, true).await
}

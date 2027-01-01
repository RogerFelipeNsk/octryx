use octryx_adapters::{
    Adapter, AdapterError, ClaudeAdapter, SessionSpec, SpawnPlan, StateDetector, VersionCheck,
};
use octryx_core::SubjectFilter;
use octryx_core::api::{AttachFrame, METHOD_SESSION_ATTACH};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command, time::Duration};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

struct FakeAdapter(std::path::PathBuf);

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
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }
}
async fn token(path: &Path) -> String {
    for _ in 0..200 {
        if let Ok(s) = fs::read_to_string(path)
            && !s.is_empty()
        {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("token ausente")
}
async fn hook(rpc: &mut Rpc, token: &str, event: &str, payload: Value) {
    rpc.call(
        "hook.report",
        json!({"token":token,"harness":"claude-code","event":event,"payload":payload}),
    )
    .await;
}
async fn attach_terminal(socket: &Path, session: &str) -> tokio::net::unix::OwnedWriteHalf {
    let (reader, mut writer) = UnixStream::connect(socket).await.unwrap().into_split();
    let request = json!({"jsonrpc":"2.0","id":1,"method":METHOD_SESSION_ATTACH,
        "params":{"session_id":session,"cols":80,"rows":24}});
    writer
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut answer = Vec::new();
    BufReader::new(reader)
        .read_until(b'\n', &mut answer)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&answer).unwrap();
    assert!(reply.get("result").is_some(), "{reply}");
    writer
}

async fn type_in_terminal(mut writer: tokio::net::unix::OwnedWriteHalf) {
    writer
        .write_all(&AttachFrame::Data(b"1".to_vec()).encode())
        .await
        .unwrap();
    writer.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
async fn scenario(case: u8) {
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
            &format!("user.email={}@{}", "test", "invalid"),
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
    fs::write(&script, "#!/usr/bin/env python3\nimport os,time\nopen(os.environ['TOKEN_PATH'], 'w').write(os.environ['OCTRYX_SESSION_TOKEN'])\ntime.sleep(30)\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    // Sem `on`: o aviso precisa sair com a lista padrão de eventos.
    let notified = tmp.path().join("notified");
    let notifier = tmp.path().join("notify.sh");
    fs::write(
        &notifier,
        format!("#!/bin/sh\necho \"$1\" >> '{}'\n", notified.display()),
    )
    .unwrap();
    fs::set_permissions(&notifier, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(repo.join("octryx.toml"), format!("[notify]\ncommand = [\"{}\", \"{{title}}\"]\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOKEN_PATH\"]\n", notifier.display(), script.display())).unwrap();
    if case >= 6 {
        fs::write(repo.join("octryx.toml"), format!("[notify]\ncommand = []\n[policy]\nworker_sandbox = \"none\"\n[agents.claude]\ncommand = \"{}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"TOKEN_PATH\", \"HOME\"]\n", script.display())).unwrap();
    }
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
        .set_attention_notice_override(Duration::from_millis(200), Duration::from_millis(200));
    if case >= 6 {
        daemon
            .sessions()
            .set_idle_worker_notice_override(Duration::from_secs(4));
    }
    let stream = UnixStream::connect(daemon.socket_path()).await.unwrap();
    let (r, w) = stream.into_split();
    let mut rpc = Rpc(BufReader::new(r), w);
    // Pasta própria: no Linux, ao lado da pasta de dados o sandbox só libera o que já existe.
    fs::create_dir(tmp.path().join("out")).unwrap();
    let token_path = tmp.path().join("out/token");
    rpc.call("session.spawn", json!({"profile":"claude","role":"lead","workdir":repo,"session_id":"lead-test","env":{"PATH":std::env::var("PATH").unwrap_or_default(),"HOME":tmp.path(),"TOKEN_PATH":token_path},"cols":80,"rows":24})).await;
    let lead = token(&token_path).await;
    rpc.call("agent.task_create", json!({"token":lead,"task":{"id":"TASK-A","goal":"teste","acceptance":["ok"],"allowed_paths":["*"],"checks": if case == 10 { vec!["sleep 20"] } else { vec![] }}})).await;
    fs::remove_file(&token_path).unwrap();
    let spawned = rpc
        .call(
            "agent.spawn",
            json!({"token":lead,"profile":"claude","task_id":"TASK-A","prompt":"teste"}),
        )
        .await;
    let worker_id = spawned["session_id"].as_str().unwrap().to_string();
    let worker = token(&token_path).await;
    hook(
        &mut rpc,
        &worker,
        "SessionStart",
        json!({"source":"startup"}),
    )
    .await;
    hook(&mut rpc, &worker, "UserPromptSubmit", json!({})).await;
    if case >= 6 {
        if case >= 11 {
            let payload = if case == 11 {
                json!({"toolCall":{"name":"run_command","args":{"CommandLine":"pwd"}}})
            } else {
                json!({"tool_name":"Bash","tool_input":{"command":"pwd","run_in_background":true}})
            };
            hook(&mut rpc, &worker, "PreToolUse", payload).await;
            if case == 13 {
                hook(
                    &mut rpc,
                    &worker,
                    "PostToolUse",
                    json!({"tool_name":"Bash"}),
                )
                .await;
            }
        }
        if case == 10 {
            let worktree = Path::new(spawned["worktree"].as_str().unwrap());
            fs::write(worktree.join("base"), "alterado").unwrap();
            let status = Command::new("git")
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
                .env("HOME", tmp.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap();
            assert!(status.success());
            rpc.call(
                "task.signal",
                json!({"token":worker,"signal":{"kind":"submitted","commit":"HEAD"}}),
            )
            .await;
            let id = octryx_core::TaskId::new("TASK-A").unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let state = daemon.bus().get_task_state(&id).await.unwrap().unwrap();
                    if state.status == octryx_core::TaskStatus::Checking {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
        }
        hook(&mut rpc, &worker, "Stop", json!({})).await;
        if case == 7 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            hook(&mut rpc, &worker, "UserPromptSubmit", json!({})).await;
        }
        if case == 9 {
            rpc.call("run.pause", json!({"token":lead,"reason":"user_pause"}))
                .await;
        }
        tokio::time::sleep(Duration::from_secs(6)).await;
        let count = |events: Vec<octryx_bus::SequencedEvent>| {
            events
                .iter()
                .filter(|event| {
                    event.event.payload["body"].as_str().is_some_and(|body| {
                        if body.contains("em estado idle há") {
                            assert_eq!(
                                body.contains("pode estar em segundo plano"),
                                matches!(case, 11 | 12),
                                "{body}"
                            );
                        }
                        body.contains("em estado idle há")
                            && body.contains("TASK-A")
                            && body.contains(&worker_id)
                    })
                })
                .count()
        };
        let filter = SubjectFilter::parse("msgs.lead-test").unwrap();
        let events = daemon.bus().list(&filter, Some(1), 100).await.unwrap();
        assert_eq!(
            count(events),
            usize::from(case == 6 || case == 8 || case >= 11)
        );
        if case == 8 {
            hook(&mut rpc, &worker, "UserPromptSubmit", json!({})).await;
            hook(&mut rpc, &worker, "Stop", json!({})).await;
            tokio::time::sleep(Duration::from_secs(6)).await;
        } else {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let events = daemon.bus().list(&filter, Some(1), 100).await.unwrap();
        assert_eq!(
            count(events),
            if case == 8 {
                2
            } else {
                usize::from(case == 6 || case >= 11)
            }
        );
        daemon.shutdown().await.unwrap();
        return;
    }
    // A conexão RPC pode demorar mais que os 200 ms simulados. Prepare o
    // terminal antes de abrir o pedido e envie a resposta somente depois.
    let terminal = if case == 5 {
        Some(attach_terminal(daemon.socket_path(), &worker_id).await)
    } else {
        None
    };
    if case < 2 || case == 5 {
        hook(
            &mut rpc,
            &worker,
            "Notification",
            json!({"notification_type":"permission_prompt"}),
        )
        .await;
        if case == 1 {
            hook(&mut rpc, &worker, "Stop", json!({})).await;
        }
        if let Some(writer) = terminal {
            type_in_terminal(writer).await;
        }
    } else {
        let tool = if case == 3 { "Bash" } else { "Read" };
        hook(
            &mut rpc,
            &worker,
            "PreToolUse",
            json!({"tool_name":tool,"tool_input":{"file_path":"base","command":"pwd"}}),
        )
        .await;
        if case == 4 {
            hook(
                &mut rpc,
                &worker,
                "PostToolUse",
                json!({"tool_name":"Read"}),
            )
            .await;
        }
    }
    tokio::time::sleep(Duration::from_millis(700)).await;
    let events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("msgs.lead-test").unwrap(),
            Some(1),
            100,
        )
        .await
        .unwrap();
    let notices: Vec<_> = events
        .iter()
        .filter(|e| {
            e.event.payload["body"]
                .as_str()
                .is_some_and(|s| s.contains("octryx attach"))
        })
        .collect();
    let expected = usize::from(case == 0 || case == 2);
    assert_eq!(notices.len(), expected);
    let shown = fs::read_to_string(&notified).unwrap_or_default();
    assert_eq!(shown.lines().count(), expected, "{shown}");
    if case == 2 {
        assert!(
            notices[0].event.payload["body"]
                .as_str()
                .unwrap()
                .contains("pode estar esperando")
        );
    }
    if case == 5 {
        // A resposta anterior não pode suprimir um novo pedido sem resposta.
        hook(&mut rpc, &worker, "Stop", json!({})).await;
        hook(&mut rpc, &worker, "UserPromptSubmit", json!({})).await;
        hook(
            &mut rpc,
            &worker,
            "Notification",
            json!({"notification_type":"permission_prompt"}),
        )
        .await;
        tokio::time::timeout(Duration::from_secs(3), async {
            while fs::read_to_string(&notified).unwrap_or_default().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("o segundo pedido precisa gerar aviso");
        assert_eq!(fs::read_to_string(&notified).unwrap().lines().count(), 1);
    }
    daemon.shutdown().await.unwrap();
}
#[tokio::test]
async fn permission_notice_once() {
    scenario(0).await;
}
#[tokio::test]
async fn permission_resolved_before_deadline() {
    scenario(1).await;
}
#[tokio::test]
async fn file_tool_notice_once() {
    scenario(2).await;
}
#[tokio::test]
async fn command_has_no_notice() {
    scenario(3).await;
}
#[tokio::test]
async fn later_hook_cancels_notice() {
    scenario(4).await;
}
#[tokio::test]
async fn answered_in_the_terminal_has_no_notice() {
    scenario(5).await;
}

#[tokio::test]
async fn worker_ocioso_recebe_um_aviso_por_periodo() {
    scenario(6).await;
}

#[tokio::test]
async fn atividade_cancela_aviso_ocioso() {
    scenario(7).await;
}
#[tokio::test]
async fn novo_periodo_ocioso_avisa_novamente() {
    scenario(8).await;
}
#[tokio::test]
async fn pausa_suprime_aviso_ocioso() {
    scenario(9).await;
}

#[tokio::test]
async fn task_entregue_nao_gera_aviso_ocioso() {
    scenario(10).await;
}

#[tokio::test]
async fn aviso_ocioso_orienta_conferir_run_command() {
    scenario(11).await;
}

#[tokio::test]
async fn comando_em_segundo_plano_nao_suprime_aviso() {
    scenario(12).await;
}

#[tokio::test]
async fn hook_posterior_descarta_indicio_de_comando() {
    scenario(13).await;
}

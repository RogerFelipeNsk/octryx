use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use nix::errno::Errno;
use nix::sys::signal::kill as signal_process;
use nix::unistd::Pid;
use octryx_bus::{SqliteBus, SystemClock};
use octryx_core::api::{AgentSpawnedPayload, AgentStateChangedPayload, SessionSpawnParams};
use octryx_core::{SessionId, SessionRole, SessionState, SubjectFilter};
use octryxd::SessionService;
use tempfile::TempDir;

fn git_init(dir: &Path) {
    let status = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git init");
    assert!(status.success(), "git init falhou");
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn process_group_empty(pgid: u32) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let pgid = i32::try_from(pgid).expect("process group id fits i32");
        if matches!(
            signal_process(Pid::from_raw(-pgid), None),
            Err(Errno::ESRCH)
        ) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

async fn next_matching_event<F>(
    stream: &mut futures::stream::BoxStream<
        'static,
        Result<octryx_bus::SequencedEvent, octryx_bus::BusError>,
    >,
    mut pred: F,
) -> octryx_core::Event
where
    F: FnMut(&octryx_core::Event) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!rem.is_zero(), "timeout aguardando evento no bus");
        let item = tokio::time::timeout(rem, stream.next())
            .await
            .expect("timeout aguardando evento no bus")
            .expect("stream encerrado")
            .expect("erro no stream");
        if pred(&item.event) {
            return item.event;
        }
    }
}

#[tokio::test]
async fn session_service_codex_lifecycle_events_env_cleanup_and_token_secrecy() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();
    git_init(workdir);

    let exclude_path = workdir.join(".git/info/exclude");
    let original_exclude = "# original\n";
    fs::write(&exclude_path, original_exclude).unwrap();

    let script_path = workdir.join("fake_codex.py");
    let env_dump_path = out_tmp.path().join("child_env.txt");
    let token_dump_path = out_tmp.path().join("child_token.txt");
    write_exec_script(
        &script_path,
        r#"#!/usr/bin/env python3
import os, sys

with open(os.environ["ENV_DUMP"], "w") as f:
    for k, v in sorted(os.environ.items()):
        f.write(f"{k}={v}\n")

with open(os.environ["TOKEN_DUMP"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))

sys.stdout.write("\x1b]7501;state=idle\x07> ")
sys.stdout.flush()

for raw in sys.stdin:
    cmd = raw.strip()
    if cmd == "work":
        sys.stdout.write("\x1b]7501;state=working:app=codex\x07working\n")
        sys.stdout.flush()
    elif cmd == "perm":
        sys.stdout.write("\x1b]7501;state=blocked:app=codex:kind=permission\x07Allow?\n")
        sys.stdout.flush()
    elif cmd == "idle_dup":
        # Emite idle e depois done (mesmo estado Idle, detalhe diferente -> G6 deduplica)
        sys.stdout.write("\x1b]7501;state=idle\x07\x1b]7501;state=done\x07> ")
        sys.stdout.flush()
    elif cmd == "exit":
        sys.exit(0)
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[agents.codex]
command = "{}"
adapter = "codex"
env_allow = ["PATH", "ENV_DUMP", "TOKEN_DUMP", "ALLOWED_VAR"]
"#,
            script_path.display()
        ),
    )
    .unwrap();

    let bus: Arc<dyn octryx_bus::EventBus> =
        Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
    let service = SessionService::with_octryx_bin(
        Arc::clone(&bus),
        Arc::new(SystemClock),
        data_dir.path().to_path_buf(),
        Path::new("/usr/local/bin/octryx").to_path_buf(),
    );

    let mut sub = bus
        .subscribe(SubjectFilter::parse("agents.>").unwrap(), Some(1))
        .await
        .unwrap();

    let mut req_env = BTreeMap::new();
    req_env.insert("PATH".to_string(), std::env::var("PATH").unwrap());
    req_env.insert("ENV_DUMP".to_string(), env_dump_path.display().to_string());
    req_env.insert(
        "TOKEN_DUMP".to_string(),
        token_dump_path.display().to_string(),
    );
    req_env.insert("ALLOWED_VAR".to_string(), "permitida".to_string());
    req_env.insert(
        "FORBIDDEN_SECRET".to_string(),
        "segredo-proibido".to_string(),
    );

    let res = service
        .spawn(SessionSpawnParams {
            profile: "codex".to_string(),
            role: SessionRole::Worker,
            workdir: workdir.to_path_buf(),
            session_id: Some(SessionId::new("sess-a1").unwrap()),
            task_id: None,
            extra_args: vec![],
            env: req_env,
            cols: 80,
            rows: 24,
            managed_worktree: false,
            no_sandbox: false,
        })
        .await
        .unwrap();

    assert_eq!(res.session_id.as_str(), "sess-a1");
    let session_dir = data_dir.path().join("sessions/sess-a1");
    assert!(session_dir.is_dir());
    let dir_mode = fs::metadata(&session_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert!(!workdir.join(".agents/skills/octryx-ping/SKILL.md").exists());
    assert!(
        fs::read_to_string(&exclude_path)
            .unwrap()
            .contains("# BEGIN octryx sess-a1")
    );

    // 1. Primeiro evento deve ser spawned
    let ev_spawned = next_matching_event(&mut sub, |_| true).await;
    assert_eq!(ev_spawned.event_type, "spawned");
    assert_eq!(ev_spawned.source.as_str(), "core");
    let spawned_payload: AgentSpawnedPayload =
        serde_json::from_value(ev_spawned.payload.clone()).unwrap();
    assert_eq!(spawned_payload.session.pid, Some(res.pid));
    assert!(
        !spawned_payload
            .env_keys
            .contains(&"FORBIDDEN_SECRET".to_string())
    );
    assert!(
        spawned_payload
            .env_keys
            .contains(&"ALLOWED_VAR".to_string())
    );
    assert!(spawned_payload.env_keys.contains(&"SHELL".to_string()));

    // 2. Idle inicial via OSC 7501
    let ev_idle1 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p_idle1: AgentStateChangedPayload =
        serde_json::from_value(ev_idle1.payload.clone()).unwrap();
    assert_eq!(p_idle1.from, SessionState::Starting);
    assert_eq!(p_idle1.change.state, SessionState::Idle);

    // 3. Busy via comando
    let pty = service.get_live_pty(&res.session_id).unwrap();
    pty.write(b"work\n").unwrap();
    let ev_busy = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p_busy: AgentStateChangedPayload = serde_json::from_value(ev_busy.payload.clone()).unwrap();
    assert_eq!(p_busy.from, SessionState::Idle);
    assert_eq!(p_busy.change.state, SessionState::Busy);

    // 4. NeedsAttention via OSC 7501 blocked:kind=permission
    pty.write(b"perm\n").unwrap();
    let ev_attn = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p_attn: AgentStateChangedPayload = serde_json::from_value(ev_attn.payload.clone()).unwrap();
    assert_eq!(p_attn.from, SessionState::Busy);
    assert_eq!(p_attn.change.state, SessionState::NeedsAttention);

    // 5. Idle novamente (com done repetido logo em seguida -> não pode duplicar)
    pty.write(b"idle_dup\n").unwrap();
    let ev_idle2 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p_idle2: AgentStateChangedPayload =
        serde_json::from_value(ev_idle2.payload.clone()).unwrap();
    assert_eq!(p_idle2.from, SessionState::NeedsAttention);
    assert_eq!(p_idle2.change.state, SessionState::Idle);

    // 6. Saída limpa
    pty.write(b"exit\n").unwrap();
    let ev_exited_state = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p_exited: AgentStateChangedPayload =
        serde_json::from_value(ev_exited_state.payload.clone()).unwrap();
    assert_eq!(p_exited.from, SessionState::Idle);
    assert_eq!(
        p_exited.change.state,
        SessionState::Exited { code: Some(0) }
    );

    let ev_exited = next_matching_event(&mut sub, |e| e.event_type == "exited").await;
    assert_eq!(ev_exited.payload["exit_code"], 0);
    assert_eq!(ev_exited.payload["reason"], "exit");

    // Aguarda cleanup assíncrono terminar
    let deadline = Instant::now() + Duration::from_secs(3);
    while session_dir.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert!(!session_dir.exists(), "session_dir não foi removido");
    assert!(
        !workdir.join(".agents/skills/octryx-ping/SKILL.md").exists(),
        "arquivo do adapter permaneceu no worktree"
    );
    assert!(
        !workdir.join(".agents").exists(),
        "diretório vazio .agents não foi removido"
    );
    assert_eq!(fs::read_to_string(&exclude_path).unwrap(), original_exclude);
    assert!(process_group_empty(res.pid), "processo órfão encontrado");

    // Verifica ambiente real do filho (F3)
    let child_env = fs::read_to_string(&env_dump_path).unwrap();
    assert!(child_env.contains("ALLOWED_VAR=permitida\n"), "{child_env}");
    assert!(child_env.contains("SHELL=/bin/sh\n"), "{child_env}");
    assert!(
        !child_env.contains("FORBIDDEN_SECRET"),
        "variável proibida vazou para o filho:\n{child_env}"
    );
    assert!(
        !child_env.contains("HOME="),
        "HOME não permitido vazou:\n{child_env}"
    );

    // Verifica que o valor do token NÃO aparece em nenhum evento publicado (G3)
    let actual_token = fs::read_to_string(&token_dump_path).unwrap();
    assert!(!actual_token.trim().is_empty());
    let all_events = bus
        .list(&SubjectFilter::parse(">").unwrap(), Some(1), 100)
        .await
        .unwrap();
    for seq_ev in &all_events {
        let serialized = serde_json::to_string(&seq_ev.event).unwrap();
        assert!(
            !serialized.contains(&actual_token),
            "token vazou no evento {}: {serialized}",
            seq_ev.seq
        );
    }

    // Verifica ordem e ausência de estados repetidos
    let agent_events: Vec<_> = all_events
        .iter()
        .filter(|e| e.event.subject.as_str().starts_with("agents.sess-a1."))
        .collect();
    assert_eq!(agent_events.first().unwrap().event.event_type, "spawned");
    assert_eq!(agent_events.last().unwrap().event.event_type, "exited");
    let states: Vec<SessionState> = agent_events
        .iter()
        .filter(|e| e.event.event_type == "state_changed")
        .map(|e| {
            serde_json::from_value::<AgentStateChangedPayload>(e.event.payload.clone())
                .unwrap()
                .change
                .state
        })
        .collect();
    assert_eq!(
        states,
        vec![
            SessionState::Idle,
            SessionState::Busy,
            SessionState::NeedsAttention,
            SessionState::Idle,
            SessionState::Exited { code: Some(0) },
        ]
    );

    service.shutdown_all().await;
}

#[tokio::test]
async fn session_service_generic_screen_debounce_silence_and_shutdown_kill() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();

    let script_path = workdir.join("fake_generic.py");
    write_exec_script(
        &script_path,
        r#"#!/usr/bin/env python3
import sys

sys.stdout.write("ready\n$ ")
sys.stdout.flush()

for raw in sys.stdin:
    cmd = raw.strip()
    if cmd == "burst":
        # Saída sem prompt -> deve virar Busy e depois voltar a Idle por silêncio
        sys.stdout.write("processando tarefa sem prompt...\n")
        sys.stdout.flush()
    elif cmd == "perm":
        sys.stdout.write("Allow? [y/n] ")
        sys.stdout.flush()
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH"]
"#,
            script_path.display()
        ),
    )
    .unwrap();

    let bus: Arc<dyn octryx_bus::EventBus> =
        Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
    let service = SessionService::new(
        Arc::clone(&bus),
        Arc::new(SystemClock),
        data_dir.path().to_path_buf(),
    );

    let mut sub = bus
        .subscribe(SubjectFilter::parse("agents.sess-gen.>").unwrap(), Some(1))
        .await
        .unwrap();

    let mut req_env = BTreeMap::new();
    req_env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

    let res = service
        .spawn(SessionSpawnParams {
            profile: "custom".to_string(),
            role: SessionRole::Worker,
            workdir: workdir.to_path_buf(),
            session_id: Some(SessionId::new("sess-gen").unwrap()),
            task_id: None,
            extra_args: vec![],
            env: req_env,
            cols: 80,
            rows: 24,
            managed_worktree: false,
            no_sandbox: false,
        })
        .await
        .unwrap();

    let _spawned = next_matching_event(&mut sub, |e| e.event_type == "spawned").await;
    // Saída inicial -> Busy, depois 150ms -> on_screen vê '$' -> Idle
    let ev1 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    assert_eq!(
        serde_json::from_value::<AgentStateChangedPayload>(ev1.payload)
            .unwrap()
            .change
            .state,
        SessionState::Busy
    );
    let ev2 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    assert_eq!(
        serde_json::from_value::<AgentStateChangedPayload>(ev2.payload)
            .unwrap()
            .change
            .state,
        SessionState::Idle
    );

    // Burst sem prompt -> Busy -> silêncio (~800ms) -> Idle
    let pty = service.get_live_pty(&res.session_id).unwrap();
    pty.write(b"burst\n").unwrap();
    let ev3 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    assert_eq!(
        serde_json::from_value::<AgentStateChangedPayload>(ev3.payload)
            .unwrap()
            .change
            .state,
        SessionState::Busy
    );
    let ev4 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p4: AgentStateChangedPayload = serde_json::from_value(ev4.payload).unwrap();
    assert_eq!(p4.change.state, SessionState::Idle);
    assert_eq!(p4.change.source, octryx_core::StateSource::Silence);

    // Permissão na tela -> NeedsAttention (via on_screen após 150ms)
    pty.write(b"perm\n").unwrap();
    let ev5 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    assert_eq!(
        serde_json::from_value::<AgentStateChangedPayload>(ev5.payload)
            .unwrap()
            .change
            .state,
        SessionState::Busy
    );
    let ev6 = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    assert_eq!(
        serde_json::from_value::<AgentStateChangedPayload>(ev6.payload)
            .unwrap()
            .change
            .state,
        SessionState::NeedsAttention
    );

    // Desligamento do serviço encerra a sessão sem órfãos e remove session_dir
    service.shutdown_all().await;
    let ev_exit = next_matching_event(&mut sub, |e| e.event_type == "exited").await;
    assert_eq!(ev_exit.payload["reason"], "daemon_shutdown");
    assert!(!data_dir.path().join("sessions/sess-gen").exists());
    assert!(process_group_empty(res.pid));
}

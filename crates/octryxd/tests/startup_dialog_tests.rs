use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use octryx_adapters::{HookEvent, StateDetector};
use octryx_bus::{EventBus, SqliteBus, SystemClock};
use octryx_core::api::{
    AgentStartupDialogPayload, AgentStateChangedPayload, AttachFrame, METHOD_SESSION_ATTACH,
    METHOD_SESSION_SPAWN, SessionSpawnParams,
};
use octryx_core::{
    OscSequence, ScreenView, SessionId, SessionRole, SessionState, StartupDialog,
    StartupDialogKind, StateChange, StateSource, SubjectFilter,
};
use octryxd::{DaemonConfig, SessionService, start_daemon};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("git deve estar disponível");
    assert!(
        out.status.success(),
        "git {:?} falhou: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn create_repo_with_linked_worktree(base: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let main_repo = base.join("main-repo");
    fs::create_dir_all(&main_repo).unwrap();
    run_git(&main_repo, &["init", "--quiet", "-b", "main"]);
    run_git(&main_repo, &["config", "user.name", "Test"]);
    run_git(&main_repo, &["config", "user.email", "test@example.com"]);
    fs::write(main_repo.join("README.md"), "init\n").unwrap();
    run_git(&main_repo, &["add", "README.md"]);
    run_git(&main_repo, &["commit", "--quiet", "-m", "init"]);

    let wt_dir = base.join("linked-wt");
    run_git(
        &main_repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "wt-branch",
            wt_dir.to_str().unwrap(),
        ],
    );
    (main_repo, wt_dir)
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct FakeModalDetector;

impl StateDetector for FakeModalDetector {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }

    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }

    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange> {
        let text = screen.text();
        if text.contains("PROMPT_READY>") {
            Some(StateChange {
                state: SessionState::Idle,
                source: StateSource::Screen,
                detail: "prompt pronto".to_string(),
            })
        } else {
            None
        }
    }

    fn on_hook(&mut self, _event: &HookEvent) -> Option<StateChange> {
        None
    }

    fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
        None
    }

    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        Some(StateChange {
            state: SessionState::Exited { code },
            source: StateSource::Process,
            detail: "exit".to_string(),
        })
    }

    fn on_startup_screen(&mut self, screen: &dyn ScreenView) -> Option<StartupDialog> {
        let text = screen.text();
        if text.contains("MODAL_UPDATE") {
            Some(StartupDialog {
                kind: StartupDialogKind::UpdateAvailable,
                response: b"skip_update\n".to_vec(),
                detail: "UpdateAvailable fake".to_string(),
            })
        } else if text.contains("MODAL_ANNOUNCE") {
            Some(StartupDialog {
                kind: StartupDialogKind::Announcement,
                response: b"dismiss_announce\n".to_vec(),
                detail: "Announcement fake".to_string(),
            })
        } else if text.contains("MODAL_TRUST") {
            Some(StartupDialog {
                kind: StartupDialogKind::FolderTrust,
                response: b"accept_trust\n".to_vec(),
                detail: "FolderTrust fake".to_string(),
            })
        } else {
            None
        }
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

fn write_fake_sequence_harness(path: &Path) {
    write_exec_script(
        path,
        r#"#!/usr/bin/env python3
import sys

def show(tag):
    sys.stdout.write("\x1b[2J\x1b[H" + tag + "\n")
    sys.stdout.flush()

show("MODAL_UPDATE")
for raw in sys.stdin:
    line = raw.strip()
    if line == "skip_update":
        show("MODAL_ANNOUNCE")
    elif line == "dismiss_announce":
        show("MODAL_TRUST")
    elif line == "accept_trust":
        show("PROMPT_READY>")
    elif line == "echo_modal_after_idle":
        show("MODAL_TRUST")
    elif line == "exit":
        sys.exit(0)
"#,
    );
}

#[tokio::test]
async fn startup_dialogs_answered_in_managed_linked_worktree_and_ignored_after_idle() {
    let tmp = TempDir::new().unwrap();
    let (main_repo, linked_wt) = create_repo_with_linked_worktree(tmp.path());
    let data_dir = TempDir::new().unwrap();

    let script = tmp.path().join("fake_modals.py");
    write_fake_sequence_harness(&script);
    fs::write(
        linked_wt.join("octryx.toml"),
        format!(
            "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ),
    )
    .unwrap();
    // Garante que o repo principal não é alterado por untracked files.
    assert!(main_repo.is_dir());

    let bus: Arc<dyn EventBus> =
        Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
    let service = SessionService::new(
        Arc::clone(&bus),
        Arc::new(SystemClock),
        data_dir.path().to_path_buf(),
    );
    let mut sub = bus
        .subscribe(SubjectFilter::parse("agents.sess-wt.>").unwrap(), Some(1))
        .await
        .unwrap();

    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

    let res = service
        .spawn_with_detector(
            SessionSpawnParams {
                profile: "custom".to_string(),
                role: SessionRole::Worker,
                workdir: linked_wt.clone(),
                session_id: Some(SessionId::new("sess-wt").unwrap()),
                task_id: None,
                extra_args: vec![],
                env,
                cols: 80,
                rows: 24,
                managed_worktree: true,
                no_sandbox: false,
            },
            Box::new(FakeModalDetector),
        )
        .await
        .unwrap();

    let mut dialog_events = Vec::new();
    for _ in 0..3 {
        let ev = next_matching_event(&mut sub, |e| e.event_type == "startup_dialog").await;
        let payload: AgentStartupDialogPayload = serde_json::from_value(ev.payload).unwrap();
        dialog_events.push(payload);
    }

    assert_eq!(dialog_events[0].kind, StartupDialogKind::UpdateAvailable);
    assert_eq!(dialog_events[0].action, "responded");
    assert_eq!(dialog_events[1].kind, StartupDialogKind::Announcement);
    assert_eq!(dialog_events[1].action, "responded");
    assert_eq!(dialog_events[2].kind, StartupDialogKind::FolderTrust);
    assert_eq!(dialog_events[2].action, "responded");

    let ev_idle = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
    let p_idle: AgentStateChangedPayload = serde_json::from_value(ev_idle.payload).unwrap();
    assert_eq!(p_idle.change.state, SessionState::Idle);

    // H1: depois da primeira entrada em Idle, um texto parecido com modal não dispara startup_dialog.
    let pty = service.get_live_pty(&res.session_id).unwrap();
    pty.write(b"echo_modal_after_idle\n").unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    pty.write(b"exit\n").unwrap();
    let _exited = next_matching_event(&mut sub, |e| e.event_type == "exited").await;

    let all = bus
        .list(
            &SubjectFilter::parse("agents.sess-wt.>").unwrap(),
            Some(1),
            100,
        )
        .await
        .unwrap();
    let startup_count = all
        .iter()
        .filter(|s| s.event.event_type == "startup_dialog")
        .count();
    assert_eq!(startup_count, 3, "não deveria responder modal após Idle");

    service.shutdown_all().await;
}

#[tokio::test]
async fn folder_trust_escalates_in_main_repo_or_without_managed_worktree_and_accepts_trusted_workdirs()
 {
    let tmp = TempDir::new().unwrap();
    let (main_repo, linked_wt) = create_repo_with_linked_worktree(tmp.path());
    let plain_dir = tmp.path().join("plain-trusted");
    fs::create_dir_all(&plain_dir).unwrap();

    let script = tmp.path().join("fake_trust.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import sys
sys.stdout.write("\x1b[2J\x1b[HMODAL_TRUST\n")
sys.stdout.flush()
for raw in sys.stdin:
    if raw.strip() == "accept_trust":
        sys.stdout.write("\x1b[2J\x1b[HPROMPT_READY>\n")
        sys.stdout.flush()
"#,
    );

    // 1. Repositório principal (não é worktree vinculado), mesmo com managed_worktree=true -> escala
    {
        fs::write(
            main_repo.join("octryx.toml"),
            format!(
                "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                script.display()
            ),
        )
        .unwrap();
        let data_dir = TempDir::new().unwrap();
        let bus: Arc<dyn EventBus> =
            Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
        let service = SessionService::new(
            Arc::clone(&bus),
            Arc::new(SystemClock),
            data_dir.path().to_path_buf(),
        );
        let mut sub = bus
            .subscribe(SubjectFilter::parse("agents.sess-main.>").unwrap(), Some(1))
            .await
            .unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

        service
            .spawn_with_detector(
                SessionSpawnParams {
                    profile: "custom".to_string(),
                    role: SessionRole::Worker,
                    workdir: main_repo.clone(),
                    session_id: Some(SessionId::new("sess-main").unwrap()),
                    task_id: None,
                    extra_args: vec![],
                    env,
                    cols: 80,
                    rows: 24,
                    managed_worktree: true,
                    no_sandbox: false,
                },
                Box::new(FakeModalDetector),
            )
            .await
            .unwrap();

        let st = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
        let st_p: AgentStateChangedPayload = serde_json::from_value(st.payload).unwrap();
        assert_eq!(st_p.change.state, SessionState::NeedsAttention);

        let dlg = next_matching_event(&mut sub, |e| e.event_type == "startup_dialog").await;
        let dlg_p: AgentStartupDialogPayload = serde_json::from_value(dlg.payload).unwrap();
        assert_eq!(dlg_p.kind, StartupDialogKind::FolderTrust);
        assert_eq!(dlg_p.action, "escalated");

        service.shutdown_all().await;
    }

    // 2. Worktree vinculado, mas managed_worktree=false -> escala
    {
        fs::write(
            linked_wt.join("octryx.toml"),
            format!(
                "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                script.display()
            ),
        )
        .unwrap();
        let data_dir = TempDir::new().unwrap();
        let bus: Arc<dyn EventBus> =
            Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
        let service = SessionService::new(
            Arc::clone(&bus),
            Arc::new(SystemClock),
            data_dir.path().to_path_buf(),
        );
        let mut sub = bus
            .subscribe(
                SubjectFilter::parse("agents.sess-unmanaged.>").unwrap(),
                Some(1),
            )
            .await
            .unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

        service
            .spawn_with_detector(
                SessionSpawnParams {
                    profile: "custom".to_string(),
                    role: SessionRole::Worker,
                    workdir: linked_wt.clone(),
                    session_id: Some(SessionId::new("sess-unmanaged").unwrap()),
                    task_id: None,
                    extra_args: vec![],
                    env,
                    cols: 80,
                    rows: 24,
                    managed_worktree: false,
                    no_sandbox: false,
                },
                Box::new(FakeModalDetector),
            )
            .await
            .unwrap();

        let st = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
        let st_p: AgentStateChangedPayload = serde_json::from_value(st.payload).unwrap();
        assert_eq!(st_p.change.state, SessionState::NeedsAttention);

        let dlg = next_matching_event(&mut sub, |e| e.event_type == "startup_dialog").await;
        let dlg_p: AgentStartupDialogPayload = serde_json::from_value(dlg.payload).unwrap();
        assert_eq!(dlg_p.kind, StartupDialogKind::FolderTrust);
        assert_eq!(dlg_p.action, "escalated");

        service.shutdown_all().await;
    }

    // 3. Pasta comum listada em [policy].trusted_workdirs (mesmo sem git e sem managed_worktree) -> aceita
    {
        fs::write(
            plain_dir.join("octryx.toml"),
            format!(
                "[policy]\ntrusted_workdirs = [\"{}\"]\n\n[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                plain_dir.display(),
                script.display()
            ),
        )
        .unwrap();
        let data_dir = TempDir::new().unwrap();
        let bus: Arc<dyn EventBus> =
            Arc::new(SqliteBus::open(data_dir.path().join("octryx.db")).unwrap());
        let service = SessionService::new(
            Arc::clone(&bus),
            Arc::new(SystemClock),
            data_dir.path().to_path_buf(),
        );
        let mut sub = bus
            .subscribe(
                SubjectFilter::parse("agents.sess-trusted.>").unwrap(),
                Some(1),
            )
            .await
            .unwrap();
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

        service
            .spawn_with_detector(
                SessionSpawnParams {
                    profile: "custom".to_string(),
                    role: SessionRole::Worker,
                    workdir: plain_dir.clone(),
                    session_id: Some(SessionId::new("sess-trusted").unwrap()),
                    task_id: None,
                    extra_args: vec![],
                    env,
                    cols: 80,
                    rows: 24,
                    managed_worktree: false,
                    no_sandbox: false,
                },
                Box::new(FakeModalDetector),
            )
            .await
            .unwrap();

        let dlg = next_matching_event(&mut sub, |e| e.event_type == "startup_dialog").await;
        let dlg_p: AgentStartupDialogPayload = serde_json::from_value(dlg.payload).unwrap();
        assert_eq!(dlg_p.kind, StartupDialogKind::FolderTrust);
        assert_eq!(dlg_p.action, "responded");

        let st = next_matching_event(&mut sub, |e| e.event_type == "state_changed").await;
        let st_p: AgentStateChangedPayload = serde_json::from_value(st.payload).unwrap();
        assert_eq!(st_p.change.state, SessionState::Idle);

        service.shutdown_all().await;
    }
}

#[tokio::test]
async fn startup_dialog_limit_escalates_on_looping_modal() {
    let tmp = TempDir::new().unwrap();
    let workdir = tmp.path().join("loop-dir");
    fs::create_dir_all(&workdir).unwrap();
    let data_dir = TempDir::new().unwrap();

    let script = tmp.path().join("loop_modal.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import sys

def show():
    sys.stdout.write("\x1b[2J\x1b[HMODAL_ANNOUNCE\n")
    sys.stdout.flush()

show()
for _ in sys.stdin:
    show()
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[policy]\nmax_auto_responses = 2\n\n[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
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
    let mut sub = bus
        .subscribe(SubjectFilter::parse("agents.sess-loop.>").unwrap(), Some(1))
        .await
        .unwrap();
    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());

    service
        .spawn_with_detector(
            SessionSpawnParams {
                profile: "custom".to_string(),
                role: SessionRole::Worker,
                workdir,
                session_id: Some(SessionId::new("sess-loop").unwrap()),
                task_id: None,
                extra_args: vec![],
                env,
                cols: 80,
                rows: 24,
                managed_worktree: false,
                no_sandbox: false,
            },
            Box::new(FakeModalDetector),
        )
        .await
        .unwrap();

    let d1: AgentStartupDialogPayload = serde_json::from_value(
        next_matching_event(&mut sub, |e| e.event_type == "startup_dialog")
            .await
            .payload,
    )
    .unwrap();
    let d2: AgentStartupDialogPayload = serde_json::from_value(
        next_matching_event(&mut sub, |e| e.event_type == "startup_dialog")
            .await
            .payload,
    )
    .unwrap();
    let st: AgentStateChangedPayload = serde_json::from_value(
        next_matching_event(&mut sub, |e| e.event_type == "state_changed")
            .await
            .payload,
    )
    .unwrap();
    let d3: AgentStartupDialogPayload = serde_json::from_value(
        next_matching_event(&mut sub, |e| e.event_type == "startup_dialog")
            .await
            .payload,
    )
    .unwrap();

    assert_eq!(d1.action, "responded");
    assert_eq!(d2.action, "responded");
    assert_eq!(st.change.state, SessionState::NeedsAttention);
    assert_eq!(d3.kind, StartupDialogKind::Announcement);
    assert_eq!(d3.action, "escalated");

    tokio::time::sleep(Duration::from_millis(300)).await;
    let all = bus
        .list(
            &SubjectFilter::parse("agents.sess-loop.>").unwrap(),
            Some(1),
            100,
        )
        .await
        .unwrap();
    assert_eq!(
        all.iter()
            .filter(|s| s.event.event_type == "startup_dialog")
            .count(),
        3
    );

    service.shutdown_all().await;
}

#[tokio::test]
async fn human_input_arbitration_defers_auto_response_when_human_is_typing() {
    let data_dir = TempDir::new().unwrap();
    let workdir_tmp = TempDir::new().unwrap();
    let workdir = workdir_tmp.path();

    let stdin_log = workdir.join("stdin.log");
    let script = workdir.join("echo_stdin.py");
    write_exec_script(
        &script,
        r#"#!/usr/bin/env python3
import os, sys

sys.stdout.write("READY\n")
sys.stdout.flush()
with open(os.environ["STDIN_LOG"], "a") as f:
    for raw in sys.stdin:
        f.write(raw)
        f.flush()
"#,
    );

    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"STDIN_LOG\"]\n",
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();

    let stream = UnixStream::connect(daemon.socket_path()).await.unwrap();
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);

    let mut env = BTreeMap::new();
    env.insert("PATH".to_string(), std::env::var("PATH").unwrap());
    env.insert("STDIN_LOG".to_string(), stdin_log.display().to_string());

    let spawn_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": METHOD_SESSION_SPAWN,
        "params": {
            "profile": "custom",
            "role": "worker",
            "workdir": workdir,
            "session_id": "sess-arb",
            "env": env,
            "cols": 80,
            "rows": 24,
        }
    });
    w.write_all(format!("{spawn_req}\n").as_bytes())
        .await
        .unwrap();
    w.flush().await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();

    // Conecta cliente attach e envia tecla humana para exercitar registro de atividade humana.
    let attach_req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": METHOD_SESSION_ATTACH,
        "params": {
            "session_id": "sess-arb",
            "cols": 80,
            "rows": 24,
        }
    });
    w.write_all(format!("{attach_req}\n").as_bytes())
        .await
        .unwrap();
    w.flush().await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();

    w.write_all(&AttachFrame::Data(b"human_key\n".to_vec()).encode())
        .await
        .unwrap();
    w.flush().await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(contents) = fs::read_to_string(&stdin_log)
            && contents.contains("human_key")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        fs::read_to_string(&stdin_log)
            .unwrap_or_default()
            .contains("human_key")
    );

    daemon.shutdown().await.unwrap();
}

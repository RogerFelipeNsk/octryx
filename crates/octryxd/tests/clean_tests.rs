use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use octryx_bus::{EventBus, SqliteBus, SystemClock};
use octryx_core::api::{
    AgentSpawnParams, AgentSpawnResult, AgentSpawnedPayload, CheckpointManifest, CleanApplyParams,
    CleanApplyResult, CleanListResult, ERR_FORBIDDEN, METHOD_AGENT_SPAWN, METHOD_CLEAN_APPLY,
    METHOD_CLEAN_LIST, METHOD_SESSION_GET, METHOD_SESSION_SPAWN, ManifestSession, PauseReason,
    SessionInfo, SessionSandbox, SessionSpawnResult,
};
use octryx_core::{
    Event, EventBuilder, EventId, Participant, RunId, SessionId, SessionRole, SessionState,
    Subject, SubjectFilter, TaskId,
};
use octryxd::{DaemonConfig, start_daemon_with_bus};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_AUTHOR_NAME", "Teste")
        .env("GIT_AUTHOR_EMAIL", "teste@example.com")
        .env("GIT_COMMITTER_NAME", "Teste")
        .env("GIT_COMMITTER_EMAIL", "teste@example.com")
        .output()
        .expect("executar git");
    assert!(
        out.status.success(),
        "git {:?} falhou em '{}': stdout='{}' stderr='{}'",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "--quiet", "-b", "main"]);
    fs::write(dir.join(".gitignore"), "target/\n.env\n").unwrap();
    fs::write(dir.join("README.md"), "base\n").unwrap();
    git(dir, &["add", ".gitignore", "README.md"]);
    git(dir, &["commit", "--quiet", "-m", "initial"]);
}

fn add_worktree(repo: &Path, wt_path: &Path, branch: &str) {
    git(
        repo,
        &[
            "worktree",
            "add",
            "-b",
            branch,
            wt_path.to_str().unwrap(),
            "main",
        ],
    );
}

fn write_octryx_toml_no_sandbox(dir: &Path, script: &Path) {
    let body = format!(
        r#"
[notify]
command = []

[policy]
worker_sandbox = "none"

[agents.fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "SOCK_PATH", "OUT_JSON"]
"#,
        script.display()
    );
    fs::write(dir.join("octryx.toml"), body).unwrap();
}

async fn publish_run_event(bus: &SqliteBus, run_id: &str, event_name: &str, payload: Value) {
    let rid = RunId::new(run_id).unwrap();
    let subject = Subject::run(&rid, event_name).unwrap();
    let ev = EventBuilder::new(subject, event_name)
        .run_id(rid)
        .payload(payload)
        .build_with_source(Participant::Core, EventId::new(), Utc::now());
    bus.publish(ev).await.unwrap();
}

async fn publish_session_spawned(
    bus: &SqliteBus,
    session_id: &str,
    run_id: &str,
    workdir: &Path,
    task_id: Option<&str>,
    exited: bool,
) {
    publish_session(
        bus,
        session_id,
        SessionRole::Worker,
        run_id,
        workdir,
        task_id,
        exited,
    )
    .await;
}

async fn publish_session(
    bus: &SqliteBus,
    session_id: &str,
    role: SessionRole,
    run_id: &str,
    workdir: &Path,
    task_id: Option<&str>,
    exited: bool,
) {
    let sid = SessionId::new(session_id).unwrap();
    let rid = RunId::new(run_id).unwrap();
    let tid = task_id.map(|t| TaskId::new(t).unwrap());
    let now = Utc::now();
    let info = SessionInfo {
        function: None,
        permissions: vec![],
        session_id: sid.clone(),
        profile: "generic".to_string(),
        adapter: "pty-generic".to_string(),
        role,
        state: if exited {
            SessionState::Exited { code: Some(0) }
        } else {
            SessionState::Idle
        },
        pid: None,
        workdir: workdir.to_path_buf(),
        task_id: tid,
        native_session_id: None,
        started_at: now,
        ended_at: exited.then_some(now),
        end_reason: exited.then(|| "exit".to_string()),
        warning: None,
        sandbox: SessionSandbox::default(),
        attached_clients: 0,
    };
    let payload = AgentSpawnedPayload {
        session: info,
        program: "fake".to_string(),
        args: Vec::new(),
        env_keys: Vec::new(),
        harness_version: None,
        model: None,
        sandbox: SessionSandbox::default(),
    };
    let ev = EventBuilder::new(Subject::agent(sid.as_str(), "spawned").unwrap(), "spawned")
        .run_id(rid)
        .payload(serde_json::to_value(payload).unwrap())
        .build_with_source(Participant::Core, EventId::new(), now);
    bus.publish(ev).await.unwrap();
    if exited {
        let ex = EventBuilder::new(Subject::agent(sid.as_str(), "exited").unwrap(), "exited")
            .payload(json!({ "code": 0, "reason": "exit" }))
            .build_with_source(Participant::Core, EventId::new(), now);
        bus.publish(ex).await.unwrap();
    }
}

fn manifest_for(run_id: &str, lead_id: &str, worker_id: &str, wt: &Path) -> CheckpointManifest {
    let now = Utc::now();
    let lead_sid = SessionId::new(lead_id).unwrap();
    let worker_sid = SessionId::new(worker_id).unwrap();
    CheckpointManifest {
        run_id: RunId::new(run_id).unwrap(),
        paused_at: now,
        reason: PauseReason::UserPause,
        clean: true,
        lead: ManifestSession {
            function: None,
            session_id: lead_sid,
            profile: "generic".to_string(),
            role: SessionRole::Lead,
            task_id: None,
            round: None,
            workdir: wt.to_path_buf(),
            checkpoint_ref: None,
            native_session_id: None,
            handoff: None,
            last_state: SessionState::Exited { code: Some(0) },
        },
        sessions: vec![ManifestSession {
            function: None,
            session_id: worker_sid,
            profile: "generic".to_string(),
            role: SessionRole::Worker,
            task_id: None,
            round: None,
            workdir: wt.to_path_buf(),
            checkpoint_ref: None,
            native_session_id: None,
            handoff: None,
            last_state: SessionState::Exited { code: Some(0) },
        }],
        pending_inbox: BTreeMap::new(),
        elapsed_minutes: BTreeMap::new(),
    }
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
        let req = json!({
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

async fn start_test_daemon(data_dir: &Path) -> (octryxd::DaemonHandle, Arc<SqliteBus>) {
    let clock = Arc::new(SystemClock);
    let bus = Arc::new(SqliteBus::open_with_clock(data_dir.join("bus.db"), clock.clone()).unwrap());
    let cfg = DaemonConfig {
        data_dir: data_dir.to_path_buf(),
        rebuild_projections: false,
    };
    let handle = start_daemon_with_bus(cfg, bus.clone(), clock)
        .await
        .unwrap();
    (handle, bus)
}

fn find_entry<'a>(
    list: &'a CleanListResult,
    name: &str,
) -> &'a octryx_core::api::CleanWorktreeEntry {
    list.entries
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("entrada '{name}' não encontrada em {:?}", list.entries))
}

fn entry_reasons(entry: &octryx_core::api::CleanWorktreeEntry) -> String {
    entry.reasons.join("; ")
}

#[tokio::test]
async fn clean_refuses_every_unsafe_reason_and_removes_only_safe_worktrees() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let wt_root = data_dir.join("worktrees");
    fs::create_dir_all(&wt_root).unwrap();

    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let outside_dir = tmp.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let outside_secret = outside_dir.join("keep.txt");
    fs::write(&outside_secret, "intacto").unwrap();

    // Repo que será removido para testar repositório ausente.
    let gone_repo = tmp.path().join("gone-repo");
    init_repo(&gone_repo);
    let wt_gone_repo = wt_root.join("wt-gone-repo");
    add_worktree(&gone_repo, &wt_gone_repo, "octryx/wt-gone-repo");
    fs::remove_dir_all(&gone_repo).unwrap();

    // Prepara lead + worker encerrado para testar run ativa (com sessão do worker já encerrada).
    let lead_tok_file = tmp.path().join("lead.tok");
    fs::write(&lead_tok_file, "").unwrap();
    let lead_script = tmp.path().join("lead_sleeper.py");
    fs::write(
        &lead_script,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ["OCTRYX_SESSION_TOKEN"])
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(15)
"#,
    )
    .unwrap();
    fs::set_permissions(&lead_script, fs::Permissions::from_mode(0o755)).unwrap();
    let quick_exit = tmp.path().join("quick_exit.py");
    fs::write(
        &quick_exit,
        "#!/usr/bin/env python3\nimport sys\nsys.exit(0)\n",
    )
    .unwrap();
    fs::set_permissions(&quick_exit, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        repo.join("octryx.toml"),
        format!(
            r#"
[notify]
command = []

[policy]
worker_sandbox = "none"

[agents.lead_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOK_OUT"]

[agents.quick_exit]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOK_OUT"]
"#,
            lead_script.display(),
            quick_exit.display(),
        ),
    )
    .unwrap();
    git(&repo, &["add", "octryx.toml"]);
    git(&repo, &["commit", "--quiet", "-m", "add test octryx.toml"]);

    // Worktrees no repo principal.
    let wt_ok = wt_root.join("wt-ok");
    let wt_paused_run = wt_root.join("wt-paused-run");
    let wt_modified = wt_root.join("wt-modified");
    let wt_untracked = wt_root.join("wt-untracked");
    let wt_ignored_env = wt_root.join("wt-ignored-env");
    let wt_stash = wt_root.join("wt-stash");
    let wt_unmerged = wt_root.join("wt-unmerged");

    add_worktree(&repo, &wt_ok, "octryx/wt-ok");
    add_worktree(&repo, &wt_paused_run, "octryx/wt-paused-run");
    add_worktree(&repo, &wt_modified, "octryx/wt-modified");
    add_worktree(&repo, &wt_untracked, "octryx/wt-untracked");
    add_worktree(&repo, &wt_ignored_env, "octryx/wt-ignored-env");
    add_worktree(&repo, &wt_stash, "octryx/wt-stash");
    add_worktree(&repo, &wt_unmerged, "octryx/wt-unmerged");

    // Link simbólico na raiz de worktrees.
    let wt_symlink = wt_root.join("wt-symlink");
    symlink(&outside_dir, &wt_symlink).unwrap();

    // Pasta comum não registrada no git.
    let wt_not_git = wt_root.join("wt-not-git");
    fs::create_dir_all(&wt_not_git).unwrap();
    fs::write(wt_not_git.join("algo.txt"), "dados").unwrap();

    // Prepara wt-ok com pastas ignoradas conhecidas (target + .octryx) e symlink interno para fora.
    fs::create_dir_all(wt_ok.join("target/debug")).unwrap();
    fs::write(wt_ok.join("target/debug/bin"), vec![1u8; 4096]).unwrap();
    symlink(&outside_secret, wt_ok.join("target/link-externo")).unwrap();
    fs::create_dir_all(wt_ok.join(".octryx")).unwrap();
    fs::write(wt_ok.join(".octryx/feedback.md"), "ok").unwrap();
    let exclude_path = PathBuf::from(git(&wt_ok, &["rev-parse", "--git-path", "info/exclude"]));
    let exclude_abs = if exclude_path.is_absolute() {
        exclude_path
    } else {
        wt_ok.join(exclude_path)
    };
    let prev_exclude = fs::read_to_string(&exclude_abs).unwrap_or_default();
    fs::write(&exclude_abs, format!("{prev_exclude}\n.octryx/\n")).unwrap();

    // Alteração local.
    fs::write(wt_modified.join("README.md"), "alterado\n").unwrap();
    // Arquivo não versionado.
    fs::write(wt_untracked.join("novo.txt"), "novo\n").unwrap();
    // Arquivo ignorado desconhecido (.env).
    fs::write(wt_ignored_env.join(".env"), "SECRET=1\n").unwrap();
    // Stash criado na branch do worktree.
    fs::write(wt_stash.join("README.md"), "wip\n").unwrap();
    git(&wt_stash, &["stash", "push", "-m", "meu stash"]);
    // Commit fora da branch principal.
    fs::write(wt_unmerged.join("feature.txt"), "feat\n").unwrap();
    git(&wt_unmerged, &["add", "feature.txt"]);
    git(&wt_unmerged, &["commit", "--quiet", "-m", "commit fora"]);

    let clock = Arc::new(octryx_bus::SystemClock);
    let bus = Arc::new(SqliteBus::open_with_clock(data_dir.join("bus.db"), clock.clone()).unwrap());

    // Run encerrada associada a wt-ok.
    publish_run_event(
        &bus,
        "run-ended",
        "started",
        json!({
            "run_id": "run-ended",
            "lead_session_id": "sess-lead-ended",
            "profile": "generic",
            "workdir": repo,
            "managed_worktree": false,
        }),
    )
    .await;
    publish_session_spawned(&bus, "wt-ok", "run-ended", &wt_ok, None, true).await;
    publish_run_event(
        &bus,
        "run-ended",
        "ended",
        json!({ "run_id": "run-ended", "keep_checkpoints": false, "summary": {} }),
    )
    .await;

    // Run pausada associada a wt-paused-run.
    publish_run_event(
        &bus,
        "run-paused",
        "started",
        json!({
            "run_id": "run-paused",
            "lead_session_id": "sess-lead-paused",
            "profile": "generic",
            "workdir": repo,
            "managed_worktree": false,
        }),
    )
    .await;
    publish_session_spawned(
        &bus,
        "wt-paused-run",
        "run-paused",
        &wt_paused_run,
        None,
        true,
    )
    .await;
    publish_run_event(
        &bus,
        "run-paused",
        "paused",
        serde_json::to_value(manifest_for(
            "run-paused",
            "sess-lead-paused",
            "wt-paused-run",
            &wt_paused_run,
        ))
        .unwrap(),
    )
    .await;

    let cfg = DaemonConfig {
        data_dir: data_dir.clone(),
        rebuild_projections: false,
    };
    let handle = start_daemon_with_bus(cfg, bus.clone(), clock)
        .await
        .unwrap();

    let mut rpc = RpcClient::connect(handle.socket_path()).await;

    // Sobe lead vivo (run ativa) e worker que sai imediatamente em worktree gerenciado.
    let lead_spawn = rpc
        .call(
            METHOD_SESSION_SPAWN,
            json!({
                "profile": "lead_fake",
                "role": "lead",
                "session_id": "lead-active",
                "workdir": repo,
                "cols": 80,
                "rows": 24,
                "env": {
                    "PATH": std::env::var("PATH").unwrap_or_default(),
                    "TOK_OUT": lead_tok_file.to_str().unwrap(),
                }
            }),
        )
        .await;
    assert!(
        lead_spawn.get("error").is_none(),
        "lead spawn: {lead_spawn}"
    );
    let tok_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let lead_token = loop {
        if let Ok(t) = fs::read_to_string(&lead_tok_file)
            && !t.trim().is_empty()
        {
            break t.trim().to_string();
        }
        assert!(
            tokio::time::Instant::now() < tok_deadline,
            "timeout token lead"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    // Esvazia TOK_OUT antes do spawn do worker (que herda o ambiente do lead).
    fs::write(&lead_tok_file, "").unwrap();
    let worker_spawn = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::to_value(AgentSpawnParams {
                function: None,
                token: lead_token,
                profile: Some("quick_exit".to_string()),
                task_id: None,
                prompt: None,
            })
            .unwrap(),
        )
        .await;
    assert!(
        worker_spawn.get("error").is_none(),
        "worker spawn: {worker_spawn}"
    );
    let worker_res: AgentSpawnResult =
        serde_json::from_value(worker_spawn["result"].clone()).unwrap();
    let active_wt_name = worker_res.session_id.to_string();
    let wt_active_run = worker_res.worktree;
    let exit_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let get = rpc
            .call(
                METHOD_SESSION_GET,
                json!({ "session_id": worker_res.session_id }),
            )
            .await;
        if get["result"]["ended_at"].is_string() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < exit_deadline,
            "worker não encerrou: {get}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let raw_list = rpc.call(METHOD_CLEAN_LIST, json!({})).await;
    assert!(raw_list.get("error").is_none(), "erro: {raw_list}");
    let list: CleanListResult = serde_json::from_value(raw_list["result"].clone()).unwrap();

    // Sem --apply nada é alterado.
    assert!(wt_ok.exists());

    assert!(
        find_entry(&list, "wt-ok").removable,
        "wt-ok: {:?}",
        find_entry(&list, "wt-ok").reasons
    );

    let e_active = find_entry(&list, &active_wt_name);
    assert!(
        !e_active.session_active,
        "sessão do worker deveria estar encerrada: {e_active:?}"
    );
    assert!(!e_active.removable);
    assert!(
        entry_reasons(e_active).contains("run ativa"),
        "{e_active:?}"
    );

    let e_paused = find_entry(&list, "wt-paused-run");
    assert!(!e_paused.removable);
    assert!(
        entry_reasons(e_paused).contains("run pausada"),
        "{e_paused:?}"
    );

    let e_mod = find_entry(&list, "wt-modified");
    assert!(!e_mod.removable);
    assert!(
        entry_reasons(e_mod).contains("alteração local"),
        "{e_mod:?}"
    );

    let e_unt = find_entry(&list, "wt-untracked");
    assert!(!e_unt.removable);
    assert!(entry_reasons(e_unt).contains("não versionado"), "{e_unt:?}");

    let e_env = find_entry(&list, "wt-ignored-env");
    assert!(!e_env.removable);
    assert!(entry_reasons(e_env).contains(".env"), "{e_env:?}");

    let e_stash = find_entry(&list, "wt-stash");
    assert!(!e_stash.removable);
    assert!(entry_reasons(e_stash).contains("stash"), "{e_stash:?}");

    let e_unmerged = find_entry(&list, "wt-unmerged");
    assert!(!e_unmerged.removable);
    assert!(
        entry_reasons(e_unmerged).contains("fora da branch principal"),
        "{e_unmerged:?}"
    );
    assert!(
        entry_reasons(e_unmerged).contains("squash"),
        "{e_unmerged:?}"
    );

    let e_gone = find_entry(&list, "wt-gone-repo");
    assert!(!e_gone.removable);
    assert!(entry_reasons(e_gone).contains("ausente"), "{e_gone:?}");

    let e_sym = find_entry(&list, "wt-symlink");
    assert!(!e_sym.removable);
    assert!(entry_reasons(e_sym).contains("link simbólico"), "{e_sym:?}");

    let e_nogit = find_entry(&list, "wt-not-git");
    assert!(!e_nogit.removable);
    assert!(!e_nogit.git_registered);
    assert!(
        entry_reasons(e_nogit).contains("não é um worktree registrado"),
        "{e_nogit:?}"
    );

    // Aplica remoção: só wt-ok deve sair, branch continua, evento publicado, alvo de symlink preservado.
    let raw_apply = rpc.call(METHOD_CLEAN_APPLY, json!({})).await;
    assert!(raw_apply.get("error").is_none(), "erro: {raw_apply}");
    let applied: CleanApplyResult = serde_json::from_value(raw_apply["result"].clone()).unwrap();

    assert_eq!(applied.removed.len(), 1, "{applied:?}");
    assert_eq!(applied.removed[0].name, "wt-ok");
    assert!(!wt_ok.exists());
    assert!(
        outside_secret.exists(),
        "alvo do symlink interno não pode ser apagado"
    );
    assert_eq!(fs::read_to_string(&outside_secret).unwrap(), "intacto");

    // Todos os demais continuam no disco.
    for kept in [
        &wt_active_run,
        &wt_paused_run,
        &wt_modified,
        &wt_untracked,
        &wt_ignored_env,
        &wt_stash,
        &wt_unmerged,
        &wt_gone_repo,
        &wt_symlink,
        &wt_not_git,
    ] {
        assert!(kept.exists(), "não deveria ter removido {}", kept.display());
    }

    // Branch de wt-ok continua existindo.
    let branch_check = git(&repo, &["branch", "--list", "octryx/wt-ok"]);
    assert!(
        branch_check.contains("octryx/wt-ok"),
        "branch apagada: {branch_check}"
    );

    // Evento runs.<run>.worktree_removed foi publicado.
    let events = bus
        .list(
            &SubjectFilter::parse("runs.run-ended.worktree_removed").unwrap(),
            Some(1),
            10,
        )
        .await
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event.payload["name"], "wt-ok");
    assert_eq!(events[0].event.payload["branch"], "octryx/wt-ok");

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn clean_apply_revalidates_before_removing_when_state_changes() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);

    let wt_race = data_dir.join("worktrees/wt-race");
    add_worktree(&repo, &wt_race, "octryx/wt-race");

    let (handle, bus) = start_test_daemon(&data_dir).await;
    publish_session(
        &bus,
        "lead-race",
        SessionRole::Lead,
        "run-race",
        &repo,
        None,
        true,
    )
    .await;
    publish_session_spawned(&bus, "wt-race", "run-race", &wt_race, None, true).await;
    let mut rpc = RpcClient::connect(handle.socket_path()).await;

    let raw_list = rpc.call(METHOD_CLEAN_LIST, json!({})).await;
    let list: CleanListResult = serde_json::from_value(raw_list["result"].clone()).unwrap();
    let race = find_entry(&list, "wt-race");
    assert!(race.removable, "{race:?}");

    // Mudança entre a lista e a remoção.
    fs::write(wt_race.join("alterado-depois.txt"), "nao apagar\n").unwrap();

    let raw_apply = rpc
        .call(
            METHOD_CLEAN_APPLY,
            serde_json::to_value(CleanApplyParams {
                candidates: Some(vec!["wt-race".to_string()]),
            })
            .unwrap(),
        )
        .await;
    let applied: CleanApplyResult = serde_json::from_value(raw_apply["result"].clone()).unwrap();

    assert!(applied.removed.is_empty(), "{applied:?}");
    assert_eq!(applied.kept.len(), 1);
    assert_eq!(applied.kept[0].name, "wt-race");
    assert!(
        wt_race.exists(),
        "mudança após a lista deve impedir remoção"
    );
    assert!(
        applied.kept[0]
            .reasons
            .iter()
            .any(|r| r.contains("não versionado"))
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn clean_mantem_worktree_recente_sem_sessao_e_libera_o_antigo() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let novo = data_dir.join("worktrees/wt-novo");
    let antigo = data_dir.join("worktrees/wt-antigo");
    add_worktree(&repo, &novo, "octryx/wt-novo");
    add_worktree(&repo, &antigo, "octryx/wt-antigo");
    fs::File::options()
        .write(true)
        .open(antigo.join(".git"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60))
        .unwrap();

    let (handle, bus) = start_test_daemon(&data_dir).await;
    publish_session(
        &bus,
        "lead-a",
        SessionRole::Lead,
        "run-a",
        &repo,
        None,
        true,
    )
    .await;
    let mut rpc = RpcClient::connect(handle.socket_path()).await;
    let raw = rpc.call(METHOD_CLEAN_APPLY, json!({})).await;
    let applied: CleanApplyResult = serde_json::from_value(raw["result"].clone()).unwrap();

    assert_eq!(applied.removed.len(), 1, "{applied:?}");
    assert_eq!(applied.removed[0].name, "wt-antigo");
    assert!(novo.exists() && !antigo.exists());
    assert!(entry_reasons(&applied.kept[0]).contains("sem sessão registrada"));
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn clean_nao_executa_git_de_repositorio_forjado_pelo_worker() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let forjado = tmp.path().join("forjado");
    init_repo(&forjado);
    let wt = data_dir.join("worktrees/wt-forjado");
    add_worktree(&forjado, &wt, "octryx/wt-forjado");
    let wt_lead = data_dir.join("worktrees/wt-do-lead");
    add_worktree(&repo, &wt_lead, "octryx/wt-do-lead");

    // Os dois repositórios tentam executar um programa por `core.fsmonitor`.
    let prova = tmp.path().join("executou");
    let script = tmp.path().join("fsmonitor.sh");
    fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", prova.display())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    for r in [&forjado, &repo] {
        git(r, &["config", "core.fsmonitor", script.to_str().unwrap()]);
    }

    let (handle, bus) = start_test_daemon(&data_dir).await;
    publish_session(
        &bus,
        "lead-f",
        SessionRole::Lead,
        "run-f",
        &repo,
        None,
        true,
    )
    .await;
    publish_session_spawned(&bus, "wt-forjado", "run-f", &wt, None, true).await;
    publish_session_spawned(&bus, "wt-do-lead", "run-f", &wt_lead, None, true).await;
    let mut rpc = RpcClient::connect(handle.socket_path()).await;
    let raw = rpc.call(METHOD_CLEAN_LIST, json!({})).await;
    let list: CleanListResult = serde_json::from_value(raw["result"].clone()).unwrap();

    let entry = find_entry(&list, "wt-forjado");
    assert!(!entry.removable);
    assert!(
        entry_reasons(entry).contains("nenhum lead conhecido"),
        "{entry:?}"
    );
    let do_lead = find_entry(&list, "wt-do-lead");
    assert!(do_lead.removable, "{do_lead:?}");
    assert!(!prova.exists(), "o daemon executou o fsmonitor do worktree");
    handle.shutdown().await.unwrap();
}

/// Filtro e fsmonitor do repositório gravam `prova` se o git do daemon os executar.
fn armar_programas_do_repo(repo: &Path, prova: &Path) {
    let p = prova.display();
    git(
        repo,
        &["config", "filter.x.clean", &format!("touch '{p}'; cat")],
    );
    git(
        repo,
        &["config", "filter.x.smudge", &format!("touch '{p}'; cat")],
    );
    git(
        repo,
        &["config", "core.fsmonitor", &format!("touch '{p}'; echo")],
    );
}

#[tokio::test]
async fn clean_nao_executa_filtro_nem_fsmonitor_ao_listar_e_remover() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join(".gitattributes"), "*.dat filter=x\n").unwrap();
    fs::write(repo.join("dado.dat"), "conteudo\n").unwrap();
    git(&repo, &["add", ".gitattributes", "dado.dat"]);
    git(&repo, &["commit", "--quiet", "-m", "dat"]);
    // Um worktree com arquivo que usa filtro e outro sem (o `.dat` é apagado e commitado).
    let wt_dat = data_dir.join("worktrees/wt-dat");
    add_worktree(&repo, &wt_dat, "octryx/wt-dat");
    git(&repo, &["rm", "--quiet", "dado.dat"]);
    git(&repo, &["commit", "--quiet", "-m", "sem dat"]);
    let wt_limpo = data_dir.join("worktrees/wt-limpo");
    add_worktree(&repo, &wt_limpo, "octryx/wt-limpo");
    // Arquivo com filtro: só a estatística do índice decide (igual é limpo, diferente é alterado).
    let wt_dat_limpo = data_dir.join("worktrees/wt-dat-limpo");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "octryx/wt-dat-limpo",
            wt_dat_limpo.to_str().unwrap(),
            "HEAD~1",
        ],
    );
    // Índice mais novo que os arquivos, sem filtro armado: nada de entrada "racy".
    std::thread::sleep(Duration::from_millis(1200));
    git(&wt_dat_limpo, &["update-index", "--refresh"]);
    git(&wt_dat, &["update-index", "--refresh"]);
    fs::write(wt_dat.join("dado.dat"), "alterado\n").unwrap();

    let prova = tmp.path().join("executou");
    armar_programas_do_repo(&repo, &prova);

    let (handle, bus) = start_test_daemon(&data_dir).await;
    publish_session(
        &bus,
        "lead-f",
        SessionRole::Lead,
        "run-f",
        &repo,
        None,
        true,
    )
    .await;
    publish_session_spawned(&bus, "wt-dat", "run-f", &wt_dat, None, true).await;
    publish_session_spawned(&bus, "wt-limpo", "run-f", &wt_limpo, None, true).await;
    publish_session_spawned(&bus, "wt-dat-limpo", "run-f", &wt_dat_limpo, None, true).await;
    let mut rpc = RpcClient::connect(handle.socket_path()).await;
    let raw = rpc.call(METHOD_CLEAN_LIST, json!({})).await;
    let list: CleanListResult = serde_json::from_value(raw["result"].clone()).unwrap();

    // Arquivo com filtro alterado não pode ser tido como limpo; o igual ao índice pode.
    assert!(find_entry(&list, "wt-dat-limpo").removable);
    let dat = find_entry(&list, "wt-dat");
    assert!(!dat.removable, "{dat:?}");
    assert!(
        entry_reasons(dat).contains("alteração local não commitada"),
        "{dat:?}"
    );
    let limpo = find_entry(&list, "wt-limpo");
    assert!(limpo.removable, "{limpo:?}");
    assert!(!prova.exists(), "o clean executou programa do repositório");

    let raw = rpc
        .call(
            METHOD_CLEAN_APPLY,
            serde_json::to_value(CleanApplyParams {
                candidates: Some(vec!["wt-limpo".to_string(), "wt-dat-limpo".to_string()]),
            })
            .unwrap(),
        )
        .await;
    let applied: CleanApplyResult = serde_json::from_value(raw["result"].clone()).unwrap();
    assert_eq!(applied.removed.len(), 2, "{applied:?}");
    assert!(!wt_limpo.exists());
    assert!(!wt_dat_limpo.exists());
    assert!(wt_dat.exists());
    assert!(!prova.exists(), "o clean executou programa do repositório");
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn clean_apply_is_refused_from_inside_agent_session() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let workdir = tmp.path().join("repo");
        init_repo(&workdir);
        let out_json = tmp.path().join("result.json");
        let script = workdir.join("agent.py");
        write_octryx_toml_no_sandbox(&workdir, &script);
        fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, os, socket, sys, time

sock_path = os.environ["SOCK_PATH"]
out_path = os.environ["OUT_JSON"]

def rpc_call(method, params):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(5.0)
    s.connect(sock_path)
    req = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    s.sendall((json.dumps(req) + "\n").encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk
    s.close()
    return json.loads(buf.decode("utf-8").splitlines()[0])

results = {
    "clean.apply": rpc_call("clean.apply", {}),
    "clean.list": rpc_call("clean.list", {}),
}
with open(out_path + ".tmp", "w") as f:
    json.dump(results, f)
os.replace(out_path + ".tmp", out_path)
sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(5)
"#,
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let (handle, bus) = start_test_daemon(&data_dir).await;
        let mut rpc = RpcClient::connect(handle.socket_path()).await;
        let spawn = rpc
            .call(
                METHOD_SESSION_SPAWN,
                json!({
                    "profile": "fake",
                    "role": "worker",
                    "workdir": workdir,
                    "cols": 80,
                    "rows": 24,
                    "env": {
                        "PATH": std::env::var("PATH").unwrap_or_default(),
                        "SOCK_PATH": handle.socket_path().to_str().unwrap(),
                        "OUT_JSON": out_json.to_str().unwrap(),
                    }
                }),
            )
            .await;
        assert!(spawn.get("error").is_none(), "spawn falhou: {spawn}");
        let spawn_res: SessionSpawnResult =
            serde_json::from_value(spawn["result"].clone()).unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let content = loop {
            if let Ok(text) = fs::read_to_string(&out_json)
                && !text.trim().is_empty()
            {
                break text;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timeout esperando agente falso"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let results: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(
            results["clean.apply"]["error"]["code"].as_i64(),
            Some(ERR_FORBIDDEN),
            "clean.apply deve ser recusado dentro de sessão: {results}"
        );
        assert!(
            results["clean.list"].get("error").is_none(),
            "clean.list deve ser permitido para leitura: {results}"
        );

        let audit: Vec<Event> = bus
            .list(
                &SubjectFilter::parse(&format!("security.{}.forbidden", spawn_res.session_id))
                    .unwrap(),
                Some(1),
                10,
            )
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.event)
            .collect();
        assert!(
            !audit.is_empty(),
            "evento security.<sessao>.forbidden esperado"
        );

        handle.shutdown().await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn concurrent_cleanup_retries_locked_item_and_preserves_external_worktrees() {
    let tmp = TempDir::new().unwrap();
    let data = tmp.path().join("data");
    let root = data.join("worktrees");
    fs::create_dir_all(&root).unwrap();
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let (daemon, bus) = start_test_daemon(&data).await;
    publish_session(
        &bus,
        "lead-safe",
        SessionRole::Lead,
        "run-safe",
        &repo,
        None,
        true,
    )
    .await;
    for (id, branch) in [
        ("a-locked", "octryx/a-locked"),
        ("b-ready", "octryx/b-ready"),
        ("outside", "personal"),
    ] {
        let path = root.join(id);
        add_worktree(&repo, &path, branch);
        publish_session_spawned(&bus, id, "run-safe", &path, None, true).await;
    }
    let external = tmp.path().join("external");
    add_worktree(&repo, &external, "octryx/external");
    let locked = root.join("a-locked");
    git(&repo, &["worktree", "lock", locked.to_str().unwrap()]);
    let mut a = RpcClient::connect(daemon.socket_path()).await;
    let mut b = RpcClient::connect(daemon.socket_path()).await;
    let (first, second) = tokio::join!(
        a.call(METHOD_CLEAN_APPLY, json!({})),
        b.call(METHOD_CLEAN_APPLY, json!({}))
    );
    let mut removed = Vec::new();
    for reply in [first, second] {
        let batch: CleanApplyResult = serde_json::from_value(reply["result"].clone()).unwrap();
        assert!(
            batch
                .kept
                .iter()
                .any(|e| e.name == "a-locked" && entry_reasons(e).contains("bloqueado"))
        );
        removed.extend(batch.removed);
    }
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].name, "b-ready");
    assert!(locked.is_dir());
    git(&repo, &["worktree", "unlock", locked.to_str().unwrap()]);
    for expected in [1, 0] {
        let reply = a.call(METHOD_CLEAN_APPLY, json!({})).await;
        let batch: CleanApplyResult = serde_json::from_value(reply["result"].clone()).unwrap();
        assert_eq!(batch.removed.len(), expected, "{batch:?}");
        assert!(batch.kept.iter().any(|e| e.name == "outside"));
    }
    assert!(!locked.exists());
    for path in [repo, external, root.join("outside")] {
        assert!(path.join("README.md").exists());
    }
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn clean_list_reports_disk_usage_categories_without_following_symlinks() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("worktrees")).unwrap();
    fs::create_dir_all(data_dir.join("sessions/s1")).unwrap();
    fs::create_dir_all(data_dir.join("boards")).unwrap();
    fs::create_dir_all(data_dir.join("runs")).unwrap();
    fs::create_dir_all(data_dir.join("sandbox")).unwrap();

    // Arquivo externo grande para garantir que symlinks nunca são seguidos.
    let external_dir = tmp.path().join("external");
    fs::create_dir_all(&external_dir).unwrap();
    let external_big = external_dir.join("big.bin");
    fs::write(&external_big, vec![7u8; 4 * 1024 * 1024]).unwrap();

    // Popula cada categoria.
    fs::write(data_dir.join("sessions/s1/session.log"), vec![1u8; 8192]).unwrap();
    symlink(&external_big, data_dir.join("sessions/s1/link-externo")).unwrap();
    fs::write(data_dir.join("octryx.db"), vec![2u8; 8192]).unwrap();
    fs::write(data_dir.join("octryx.db-wal"), vec![2u8; 4096]).unwrap();
    fs::write(data_dir.join("octryx.db-shm"), vec![2u8; 4096]).unwrap();
    fs::write(data_dir.join("boards/default.json"), vec![3u8; 4096]).unwrap();
    fs::write(data_dir.join("runs/run-1.json"), vec![4u8; 4096]).unwrap();
    fs::write(data_dir.join("sandbox/profile.sb"), vec![5u8; 4096]).unwrap();
    fs::write(data_dir.join("octryxd.log"), vec![6u8; 4096]).unwrap();
    fs::write(data_dir.join("projects.json"), vec![6u8; 4096]).unwrap();
    symlink(&external_dir, data_dir.join("symlink-externo")).unwrap();

    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let wt_ok = data_dir.join("worktrees/wt-ok");
    let wt_dirty = data_dir.join("worktrees/wt-dirty");
    let wt_unmerged = data_dir.join("worktrees/wt-unmerged");
    add_worktree(&repo, &wt_ok, "octryx/wt-ok");
    add_worktree(&repo, &wt_dirty, "octryx/wt-dirty");
    add_worktree(&repo, &wt_unmerged, "octryx/wt-unmerged");
    fs::write(wt_dirty.join("README.md"), "alteração local\n").unwrap();
    fs::write(wt_unmerged.join("extra.txt"), "commit fora\n").unwrap();
    git(&wt_unmerged, &["add", "extra.txt"]);
    git(&wt_unmerged, &["commit", "--quiet", "-m", "fora da main"]);

    let (handle, bus) = start_test_daemon(&data_dir).await;
    publish_session(
        &bus,
        "lead-cat",
        SessionRole::Lead,
        "run-cat",
        &repo,
        None,
        true,
    )
    .await;
    publish_session_spawned(&bus, "wt-ok", "run-cat", &wt_ok, None, true).await;
    publish_session_spawned(&bus, "wt-dirty", "run-cat", &wt_dirty, None, true).await;
    publish_session_spawned(&bus, "wt-unmerged", "run-cat", &wt_unmerged, None, true).await;

    let mut rpc = RpcClient::connect(handle.socket_path()).await;
    let raw = rpc.call(METHOD_CLEAN_LIST, json!({})).await;
    assert!(raw.get("error").is_none(), "erro: {raw}");
    let list: CleanListResult = serde_json::from_value(raw["result"].clone()).unwrap();

    let names: Vec<&str> = list
        .categories
        .iter()
        .map(|c| c.category.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "worktrees",
            "sessions",
            "database",
            "boards",
            "runs",
            "sandbox",
            "other"
        ]
    );

    let sum: u64 = list.categories.iter().map(|c| c.bytes).sum();
    assert_eq!(list.data_dir_total_bytes, sum);
    // Garante que o arquivo externo de 4 MiB via symlink NÃO entrou no total.
    assert!(
        list.data_dir_total_bytes < 4 * 1024 * 1024,
        "symlink externo parece ter sido seguido: {} bytes (categorias: {:?})",
        list.data_dir_total_bytes,
        list.categories
    );
    assert!(
        list.warnings
            .iter()
            .any(|w| w.contains("symlink-externo") && w.contains("link simbólico")),
        "aviso esperado para symlink-externo: {:?}",
        list.warnings
    );

    let cat = |name: &str| {
        list.categories
            .iter()
            .find(|c| c.category == name)
            .unwrap_or_else(|| panic!("categoria '{name}' ausente"))
    };
    assert_eq!(cat("worktrees").items, 3);
    assert_eq!(cat("worktrees").removable_bytes, list.removable_bytes);
    assert_eq!(cat("sessions").items, 1);
    assert!(cat("sessions").bytes > 0 && cat("sessions").bytes < 4 * 1024 * 1024);
    assert_eq!(cat("database").items, 3);
    assert!(cat("database").bytes >= 16384);
    assert_eq!(cat("boards").items, 1);
    assert!(cat("boards").bytes >= 4096);
    assert_eq!(cat("runs").items, 1);
    assert!(cat("runs").bytes >= 4096);
    assert_eq!(cat("sandbox").items, 1);
    assert!(cat("sandbox").bytes >= 4096);
    assert!(cat("other").items >= 2);
    assert!(cat("other").bytes >= 8192);

    // Simulação preserva todos os worktrees e arquivos.
    assert!(find_entry(&list, "wt-ok").removable);
    let dirty = find_entry(&list, "wt-dirty");
    assert!(!dirty.removable);
    assert!(entry_reasons(dirty).contains("alteração local"));
    let unmerged = find_entry(&list, "wt-unmerged");
    assert!(!unmerged.removable);
    assert!(entry_reasons(unmerged).contains("fora da branch principal"));
    assert!(wt_ok.exists() && wt_dirty.exists() && wt_unmerged.exists());
    assert!(external_big.exists());

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn clean_list_measures_categories_even_without_worktrees_dir() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    fs::create_dir_all(data_dir.join("sessions")).unwrap();
    fs::write(data_dir.join("sessions/info.log"), vec![1u8; 4096]).unwrap();
    fs::write(data_dir.join("octryx.db"), vec![2u8; 4096]).unwrap();
    fs::write(data_dir.join("octryxd.log"), vec![3u8; 4096]).unwrap();
    assert!(!data_dir.join("worktrees").exists());

    let (handle, _bus) = start_test_daemon(&data_dir).await;
    let mut rpc = RpcClient::connect(handle.socket_path()).await;
    let raw = rpc.call(METHOD_CLEAN_LIST, json!({})).await;
    assert!(raw.get("error").is_none(), "erro: {raw}");
    let list: CleanListResult = serde_json::from_value(raw["result"].clone()).unwrap();

    assert!(list.entries.is_empty());
    assert_eq!(list.categories.len(), 7);
    let sum: u64 = list.categories.iter().map(|c| c.bytes).sum();
    assert_eq!(list.data_dir_total_bytes, sum);
    assert!(list.data_dir_total_bytes >= 12288);

    let wt = list
        .categories
        .iter()
        .find(|c| c.category == "worktrees")
        .unwrap();
    assert_eq!(wt.bytes, 0);
    assert_eq!(wt.items, 0);
    assert_eq!(wt.removable_bytes, 0);

    let sessions = list
        .categories
        .iter()
        .find(|c| c.category == "sessions")
        .unwrap();
    assert_eq!(sessions.items, 1);
    assert!(sessions.bytes >= 4096);

    let db = list
        .categories
        .iter()
        .find(|c| c.category == "database")
        .unwrap();
    assert_eq!(db.items, 1);
    assert!(db.bytes >= 4096);

    handle.shutdown().await.unwrap();
}

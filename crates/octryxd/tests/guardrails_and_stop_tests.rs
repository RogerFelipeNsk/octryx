use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, TimeZone, Utc};
use octryx_adapters::{Adapter, AdapterError, SessionSpec, SpawnPlan, StateDetector, VersionCheck};
use octryx_bus::{EventBus, ManualClock, SqliteBus};
use octryx_core::api::{
    AgentSpawnResult, ERR_GUARDRAIL, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE,
    METHOD_SESSION_SPAWN, METHOD_SYSTEM_STOP_ALL, METHOD_TASK_SIGNAL, TaskGuardrailPayload,
};
use octryx_core::{
    OscSequence, Participant, ScreenView, StartupDialog, StateChange, SubjectFilter, TaskId,
    TaskStatus,
};
use octryxd::{DaemonConfig, start_daemon, start_daemon_with_bus};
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

async fn wait_task_status(
    daemon: &octryxd::DaemonHandle,
    task_id: &TaskId,
    expected: TaskStatus,
) -> octryx_core::TaskState {
    for _ in 0..200 {
        if let Some(st) = daemon.bus().get_task_state(task_id).await.unwrap()
            && st.status == expected
        {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let st = daemon.bus().get_task_state(task_id).await.unwrap();
    panic!("task {task_id} não chegou em {expected:?}; atual: {st:?}");
}

async fn wait_task_round(
    daemon: &octryxd::DaemonHandle,
    task_id: &TaskId,
    expected_round: u32,
) -> octryx_core::TaskState {
    for _ in 0..200 {
        if let Some(st) = daemon.bus().get_task_state(task_id).await.unwrap()
            && st.status == TaskStatus::InProgress
            && st.round == expected_round
        {
            return st;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let st = daemon.bus().get_task_state(task_id).await.unwrap();
    panic!("task {task_id} não chegou em InProgress round {expected_round}; atual: {st:?}");
}

fn write_fake_agent(path: &Path) {
    fs::write(
        path,
        r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn write_notify_recorder(script: &Path, out_file: &Path) {
    fs::write(
        script,
        format!(
            r#"#!/usr/bin/env python3
import json, sys
with open({out:?}, "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\n")
"#,
            out = out_file.display().to_string()
        ),
    )
    .unwrap();
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
}

struct NoopDetector;
impl StateDetector for NoopDetector {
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

struct ScriptReviewerAdapter(PathBuf);
impl Adapter for ScriptReviewerAdapter {
    fn id(&self) -> &str {
        "script-reviewer"
    }
    fn prepare(&self, _: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        Err(AdapterError::Unsupported {
            adapter: "script-reviewer".into(),
            operation: "prepare".into(),
        })
    }
    fn detector(&self, _: &SessionSpec) -> Box<dyn StateDetector> {
        Box::new(NoopDetector)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, _: &str) -> VersionCheck {
        VersionCheck::not_applicable()
    }
    fn oneshot_plan(&self, _: &SessionSpec, _: &str, _: &str) -> Result<SpawnPlan, AdapterError> {
        Ok(SpawnPlan {
            program: self.0.display().to_string(),
            args: Vec::new(),
            env: BTreeMap::from([("PATH".into(), std::env::var("PATH").unwrap_or_default())]),
            files: Vec::new(),
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }
    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        Ok(stdout.trim().to_string())
    }
}

#[tokio::test]
async fn guardrails_max_rounds_no_progress_repeated_failure_oscillation_and_notify() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);

    let agent_script = repo.join("agent.py");
    write_fake_agent(&agent_script);
    let notify_script = data_dir.path().join("notify.py");
    let notify_log = data_dir.path().join("notify.jsonl");
    write_notify_recorder(&notify_script, &notify_log);

    // Revisor alterna sugestões contraditórias em rodadas consecutivas para testar `oscillation`.
    let rev_count = out_tmp.path().join("rev_count.txt");
    let reviewer_script = data_dir.path().join("rev_osc.py");
    fs::write(
        &reviewer_script,
        format!(
            r#"#!/usr/bin/env python3
import json, os
p = {cnt:?}
n = int(open(p).read().strip() or "0") if os.path.exists(p) else 0
n += 1
open(p, "w").write(str(n))
sug = "usar abordagem A" if n == 1 else "usar abordagem B"
print(json.dumps({{
    "verdict": "changes_requested",
    "summary": f"ajuste {{n}}",
    "items": [{{
        "file": "src/lib.rs",
        "issue": f"trocar para {{sug}}",
        "severity": "medium",
        "acceptance_ref": 0,
        "suggestion": sug,
    }}],
}}))
"#,
            cnt = rev_count.display().to_string(),
        ),
    )
    .unwrap();
    fs::set_permissions(&reviewer_script, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        repo.join("octryx.toml"),
        format!(
            r#"[guardrails]
max_rounds = 3
same_failure_threshold = 2

[notify]
command = ["{}", "{{title}}", "{{message}}"]
on = ["escalated", "blocked", "approved"]

[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOK_OUT"]
"#,
            notify_script.display(),
            agent_script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    daemon
        .sessions()
        .set_reviewer_adapter_override(Arc::new(ScriptReviewerAdapter(reviewer_script)));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let tok_file = out_tmp.path().join("tok.txt");
    let path_env = std::env::var("PATH").unwrap_or_default();
    rpc.call(
        METHOD_SESSION_SPAWN,
        serde_json::json!({
            "profile": "custom",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-gr",
            "env": { "PATH": path_env, "TOK_OUT": tok_file.display().to_string() },
            "cols": 80,
            "rows": 24,
        }),
    )
    .await;
    let lead_tok = wait_for_file(&tok_file).await;

    // 1. max_rounds (max_rounds = 2, falhas com assinaturas diferentes para não cair em repeated_failure).
    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-GR-ROUNDS",
                "goal": "Testar max_rounds",
                "acceptance": ["ok"],
                "allowed_paths": ["src/lib.rs"],
                "checks": ["grep -q PASS src/lib.rs"],
                "limits": { "max_rounds": 2, "max_minutes": 45, "max_total_minutes": 120 },
            }
        }),
    )
    .await;
    fs::write(&tok_file, "").unwrap();
    let sw1 = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-GR-ROUNDS" }),
        )
        .await;
    let sp1: AgentSpawnResult = serde_json::from_value(sw1["result"].clone()).unwrap();
    let w1_tok = wait_for_file(&tok_file).await;

    // Rodada 1: falha de escopo (altera fora de src/lib.rs).
    fs::write(sp1.worktree.join("OUT.txt"), "fora").unwrap();
    git_in(&sp1.worktree, &["add", "OUT.txt"]);
    git_in(&sp1.worktree, &["commit", "--quiet", "-m", "r1"]);
    let c1 = git_in(&sp1.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w1_tok, "signal": { "kind": "submitted", "commit": c1 } }),
    )
    .await;
    let t_rounds = TaskId::new("T-GR-ROUNDS").unwrap();
    wait_task_round(&daemon, &t_rounds, 2).await;

    // Rodada 2: corrige arquivo fora, mas falha no comando -> estoura max_rounds=2 -> ESCALATED.
    git_in(&sp1.worktree, &["rm", "--quiet", "OUT.txt"]);
    fs::write(sp1.worktree.join("src/lib.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    git_in(&sp1.worktree, &["add", "src/lib.rs"]);
    git_in(&sp1.worktree, &["commit", "--quiet", "-m", "r2"]);
    let c2 = git_in(&sp1.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w1_tok, "signal": { "kind": "submitted", "commit": c2 } }),
    )
    .await;
    wait_task_status(&daemon, &t_rounds, TaskStatus::Escalated).await;
    let evs1 = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-GR-ROUNDS.escalated").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let p1: TaskGuardrailPayload = serde_json::from_value(evs1[0].event.payload.clone()).unwrap();
    assert_eq!(p1.guardrail, "max_rounds");

    // 2. no_progress: dois commits com mesmo diff_hash -> ESCALATED (no_progress).
    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-GR-NOPROG",
                "goal": "Testar no_progress",
                "acceptance": ["ok"],
                "allowed_paths": ["src/progress.rs"],
                "checks": ["grep -q PASS src/progress.rs"],
            }
        }),
    )
    .await;
    fs::write(&tok_file, "").unwrap();
    let sw2 = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-GR-NOPROG" }),
        )
        .await;
    let sp2: AgentSpawnResult = serde_json::from_value(sw2["result"].clone()).unwrap();
    let w2_tok = wait_for_file(&tok_file).await;

    fs::write(
        sp2.worktree.join("src/progress.rs"),
        "pub fn v() -> i32 { 1 }\n",
    )
    .unwrap();
    git_in(&sp2.worktree, &["add", "src/progress.rs"]);
    git_in(&sp2.worktree, &["commit", "--quiet", "-m", "r1"]);
    let c2_1 = git_in(&sp2.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w2_tok, "signal": { "kind": "submitted", "commit": c2_1 } }),
    )
    .await;
    let t_noprog = TaskId::new("T-GR-NOPROG").unwrap();
    wait_task_round(&daemon, &t_noprog, 2).await;

    // Commit vazio (mesmo diff_hash da rodada 1).
    git_in(
        &sp2.worktree,
        &["commit", "--quiet", "--allow-empty", "-m", "r2 vazio"],
    );
    let c2_2 = git_in(&sp2.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w2_tok, "signal": { "kind": "submitted", "commit": c2_2 } }),
    )
    .await;
    wait_task_status(&daemon, &t_noprog, TaskStatus::Escalated).await;
    let evs2 = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-GR-NOPROG.escalated").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let p2: TaskGuardrailPayload = serde_json::from_value(evs2[0].event.payload.clone()).unwrap();
    assert_eq!(p2.guardrail, "no_progress");

    // 3. repeated_failure: diff muda, mas mesma assinatura de falha 2x seguidas -> ESCALATED.
    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-GR-REPF",
                "goal": "Testar repeated_failure",
                "acceptance": ["ok"],
                "allowed_paths": ["src/retry.rs"],
                "checks": ["echo 'boom stable error' >&2; exit 1"],
            }
        }),
    )
    .await;
    fs::write(&tok_file, "").unwrap();
    let sw3 = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-GR-REPF" }),
        )
        .await;
    let sp3: AgentSpawnResult = serde_json::from_value(sw3["result"].clone()).unwrap();
    let w3_tok = wait_for_file(&tok_file).await;

    fs::write(
        sp3.worktree.join("src/retry.rs"),
        "pub fn v() -> i32 { 1 }\n",
    )
    .unwrap();
    git_in(&sp3.worktree, &["add", "src/retry.rs"]);
    git_in(&sp3.worktree, &["commit", "--quiet", "-m", "r1"]);
    let c3_1 = git_in(&sp3.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w3_tok, "signal": { "kind": "submitted", "commit": c3_1 } }),
    )
    .await;
    let t_repf = TaskId::new("T-GR-REPF").unwrap();
    wait_task_round(&daemon, &t_repf, 2).await;

    fs::write(
        sp3.worktree.join("src/retry.rs"),
        "pub fn v() -> i32 { 2 }\n",
    )
    .unwrap();
    git_in(&sp3.worktree, &["add", "src/retry.rs"]);
    git_in(&sp3.worktree, &["commit", "--quiet", "-m", "r2"]);
    let c3_2 = git_in(&sp3.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w3_tok, "signal": { "kind": "submitted", "commit": c3_2 } }),
    )
    .await;
    wait_task_status(&daemon, &t_repf, TaskStatus::Escalated).await;
    let evs3 = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-GR-REPF.escalated").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let p3: TaskGuardrailPayload = serde_json::from_value(evs3[0].event.payload.clone()).unwrap();
    assert_eq!(p3.guardrail, "repeated_failure");

    // 4. oscillation: revisor contradiz rodada anterior no mesmo (acceptance_ref, file) -> ESCALATED.
    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-GR-OSC",
                "goal": "Testar oscillation",
                "acceptance": ["implementar v()"],
                "allowed_paths": ["src/oscillation.rs"],
                "checks": [],
            }
        }),
    )
    .await;
    fs::write(&tok_file, "").unwrap();
    let sw4 = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-GR-OSC" }),
        )
        .await;
    let sp4: AgentSpawnResult = serde_json::from_value(sw4["result"].clone()).unwrap();
    let w4_tok = wait_for_file(&tok_file).await;

    fs::write(
        sp4.worktree.join("src/oscillation.rs"),
        "pub fn v() -> i32 { 10 }\n",
    )
    .unwrap();
    git_in(&sp4.worktree, &["add", "src/oscillation.rs"]);
    git_in(&sp4.worktree, &["commit", "--quiet", "-m", "r1"]);
    let c4_1 = git_in(&sp4.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w4_tok, "signal": { "kind": "submitted", "commit": c4_1 } }),
    )
    .await;
    let t_osc = TaskId::new("T-GR-OSC").unwrap();
    wait_task_round(&daemon, &t_osc, 2).await;

    fs::write(
        sp4.worktree.join("src/oscillation.rs"),
        "pub fn v() -> i32 { 20 }\n",
    )
    .unwrap();
    git_in(&sp4.worktree, &["add", "src/oscillation.rs"]);
    git_in(&sp4.worktree, &["commit", "--quiet", "-m", "r2"]);
    let c4_2 = git_in(&sp4.worktree, &["rev-parse", "HEAD"]);
    rpc.call(
        METHOD_TASK_SIGNAL,
        serde_json::json!({ "token": w4_tok, "signal": { "kind": "submitted", "commit": c4_2 } }),
    )
    .await;
    wait_task_status(&daemon, &t_osc, TaskStatus::Escalated).await;
    let evs4 = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-GR-OSC.escalated").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let p4: TaskGuardrailPayload = serde_json::from_value(evs4[0].event.payload.clone()).unwrap();
    assert_eq!(p4.guardrail, "oscillation");

    // Verifica que o comando de notificação recebeu os argumentos corretos para todas as escaladas.
    let notify_raw = wait_for_file(&notify_log).await;
    for _ in 0..50 {
        if fs::read_to_string(&notify_log).unwrap().lines().count() >= 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let lines: Vec<Vec<String>> = fs::read_to_string(&notify_log)
        .unwrap_or(notify_raw)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        lines.len() >= 4,
        "esperava 4 notificações, recebeu {}",
        lines.len()
    );
    assert!(
        lines
            .iter()
            .any(|args| args[0].contains("T-GR-ROUNDS") && args[0].contains("max_rounds"))
    );
    assert!(
        lines
            .iter()
            .any(|args| args[0].contains("T-GR-NOPROG") && args[0].contains("no_progress"))
    );
    assert!(
        lines
            .iter()
            .any(|args| args[0].contains("T-GR-REPF") && args[0].contains("repeated_failure"))
    );
    assert!(
        lines
            .iter()
            .any(|args| args[0].contains("T-GR-OSC") && args[0].contains("oscillation"))
    );

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn guardrails_round_timeout_and_total_time_with_injectable_clock_and_timer() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);

    let agent_script = repo.join("agent.py");
    write_fake_agent(&agent_script);
    let notify_script = data_dir.path().join("notify.py");
    let notify_log = data_dir.path().join("notify.jsonl");
    write_notify_recorder(&notify_script, &notify_log);

    fs::write(
        repo.join("octryx.toml"),
        format!(
            r#"[notify]
command = ["{}", "{{title}}", "{{message}}"]
on = ["escalated", "blocked", "approved"]

[agents.custom]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOK_OUT"]
"#,
            notify_script.display(),
            agent_script.display()
        ),
    )
    .unwrap();

    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap(),
    ));
    let bus: Arc<dyn EventBus> = Arc::new(
        SqliteBus::open_with_clock(data_dir.path().join("octryx.db"), Arc::clone(&clock) as _)
            .unwrap(),
    );
    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        Arc::clone(&clock) as _,
    )
    .await
    .unwrap();

    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let tok_file = out_tmp.path().join("tok.txt");
    let path_env = std::env::var("PATH").unwrap_or_default();

    rpc.call(
        METHOD_SESSION_SPAWN,
        serde_json::json!({
            "profile": "custom",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-clk",
            "env": { "PATH": path_env, "TOK_OUT": tok_file.display().to_string() },
            "cols": 80,
            "rows": 24,
        }),
    )
    .await;
    let lead_tok = wait_for_file(&tok_file).await;

    // 1. round_timeout via relógio injetável ManualClock: avança > max_minutes e sinaliza.
    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-CLK-RT",
                "goal": "Testar round_timeout com relógio manual",
                "acceptance": ["ok"],
                "allowed_paths": ["src/round.rs"],
                "limits": { "max_rounds": 3, "max_minutes": 10, "max_total_minutes": 30 },
            }
        }),
    )
    .await;
    fs::write(&tok_file, "").unwrap();
    rpc.call(
        METHOD_AGENT_SPAWN,
        serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-CLK-RT" }),
    )
    .await;
    let w1_tok = wait_for_file(&tok_file).await;

    clock.advance(ChronoDuration::minutes(11));
    let sig_rt = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({ "token": w1_tok, "signal": { "kind": "progress", "note": "tarde" } }),
        )
        .await;
    // O watchdog e este sinal observam o mesmo avanço do relógio; se o watchdog ganhar a
    // corrida, a task já estará bloqueada e o sinal responde com invalid_transition (-32001).
    assert!(
        [ERR_GUARDRAIL, -32001].contains(&sig_rt["error"]["code"].as_i64().unwrap_or_default()),
        "resposta inesperada: {sig_rt:?}"
    );

    let st_rt = wait_task_status(
        &daemon,
        &TaskId::new("T-CLK-RT").unwrap(),
        TaskStatus::Blocked,
    )
    .await;
    assert_eq!(st_rt.status, TaskStatus::Blocked);
    let b_evs = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-CLK-RT.blocked").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let bp: TaskGuardrailPayload = serde_json::from_value(b_evs[0].event.payload.clone()).unwrap();
    assert_eq!(bp.guardrail, "round_timeout");

    // 2. total_time via relógio injetável ManualClock: avança > max_total_minutes -> ESCALATED.
    clock.set(Utc.with_ymd_and_hms(2026, 11, 20, 14, 0, 0).unwrap());
    let create_tt = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "T-CLK-TT",
                    "goal": "Testar total_time com relógio manual",
                    "acceptance": ["ok"],
                    "allowed_paths": ["src/clock.rs"],
                    "limits": { "max_rounds": 3, "max_minutes": 10, "max_total_minutes": 15 },
                }
            }),
        )
        .await;
    assert!(
        create_tt.get("error").is_none(),
        "create T-CLK-TT falhou: {create_tt:?}"
    );
    fs::write(&tok_file, "").unwrap();
    let spawn_tt = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-CLK-TT" }),
        )
        .await;
    assert!(
        spawn_tt.get("error").is_none(),
        "spawn T-CLK-TT falhou: {spawn_tt:?}"
    );
    let w2_tok = wait_for_file(&tok_file).await;

    clock.advance(ChronoDuration::minutes(16));
    let sig_tt = rpc
        .call(
            METHOD_TASK_SIGNAL,
            serde_json::json!({ "token": w2_tok, "signal": { "kind": "progress", "note": "tarde" } }),
        )
        .await;
    // O watchdog e este sinal observam o mesmo avanço do relógio; se o watchdog ganhar a
    // corrida, a task já estará escalada e o sinal responde com invalid_transition (-32001).
    assert!(
        [ERR_GUARDRAIL, -32001].contains(&sig_tt["error"]["code"].as_i64().unwrap_or_default()),
        "resposta inesperada: {sig_tt:?}"
    );

    wait_task_status(
        &daemon,
        &TaskId::new("T-CLK-TT").unwrap(),
        TaskStatus::Escalated,
    )
    .await;
    let e_evs = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-CLK-TT.escalated").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let ep: TaskGuardrailPayload = serde_json::from_value(e_evs[0].event.payload.clone()).unwrap();
    assert_eq!(ep.guardrail, "total_time");

    // 3. Watchdog assíncrono sem polling: dispara automaticamente por inatividade.
    daemon
        .sessions()
        .set_round_timeout_override(Duration::from_millis(120));
    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-WATCHDOG",
                "goal": "Testar timer assíncrono de round_timeout",
                "acceptance": ["ok"],
                "allowed_paths": ["src/watchdog.rs"],
            }
        }),
    )
    .await;
    fs::write(&tok_file, "").unwrap();
    let w3_spawn = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({ "token": lead_tok, "profile": "custom", "task_id": "T-WATCHDOG" }),
        )
        .await;
    assert!(w3_spawn.get("error").is_none(), "{w3_spawn:?}");
    let w3_spawned: AgentSpawnResult = serde_json::from_value(w3_spawn["result"].clone()).unwrap();
    let _w3_tok = wait_for_file(&tok_file).await;

    // Aguarda a sessão atingir Idle (após SCREEN_DEBOUNCE) e o eco do prompt inicial assentar
    // antes de avançar o ManualClock, evitando que `note_activity(clock.now())` sobrescreva
    // `last_activity_at` com o relógio já avançado.
    let w3_state_filter =
        SubjectFilter::parse(&format!("agents.{}.state_changed", w3_spawned.session_id)).unwrap();
    let idle_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let evs = daemon
            .bus()
            .list(&w3_state_filter, Some(1), 20)
            .await
            .unwrap();
        let reached_idle = evs.iter().any(|s| {
            serde_json::from_value::<octryx_core::api::AgentStateChangedPayload>(
                s.event.payload.clone(),
            )
            .is_ok_and(|p| p.change.state == octryx_core::SessionState::Idle)
        });
        if reached_idle {
            break;
        }
        assert!(
            tokio::time::Instant::now() < idle_deadline,
            "timeout aguardando w3 atingir Idle"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Primeiro entra na janela de aviso (limiar = 20% de 120 ms), depois passa do prazo.
    let worker_filter = SubjectFilter::parse(&format!("msgs.{}", w3_spawned.session_id)).unwrap();
    clock.advance(ChronoDuration::milliseconds(100));
    let warn_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let msgs = daemon
            .bus()
            .list(&worker_filter, Some(1), 20)
            .await
            .unwrap();
        if msgs.iter().any(|s| s.event.source == Participant::Core) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < warn_deadline,
            "timeout aguardando o aviso de limite ao worker"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        daemon
            .bus()
            .get_task_state(&TaskId::new("T-WATCHDOG").unwrap())
            .await
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::InProgress,
        "o aviso chega antes do bloqueio"
    );
    clock.advance(ChronoDuration::milliseconds(200));
    wait_task_status(
        &daemon,
        &TaskId::new("T-WATCHDOG").unwrap(),
        TaskStatus::Blocked,
    )
    .await;
    let worker_msgs = daemon
        .bus()
        .list(
            &SubjectFilter::parse(&format!("msgs.{}", w3_spawned.session_id)).unwrap(),
            Some(1),
            20,
        )
        .await
        .unwrap();
    let lead_msgs = daemon
        .bus()
        .list(&SubjectFilter::parse("msgs.lead-clk").unwrap(), Some(1), 20)
        .await
        .unwrap();
    let blocked = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-WATCHDOG.blocked").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    for msgs in [&worker_msgs, &lead_msgs] {
        let notices: Vec<_> = msgs
            .iter()
            .filter(|s| {
                s.event.source == Participant::Core
                    && s.event
                        .task_id
                        .as_ref()
                        .is_some_and(|id| id.as_str() == "T-WATCHDOG")
                    && s.event.payload["body"]
                        .as_str()
                        .is_some_and(|b| b.contains("faltam") || b.contains("perto do limite"))
            })
            .collect();
        assert_eq!(
            notices.len(),
            1,
            "esperado um aviso runtime para task: {msgs:?}"
        );
        assert!(
            notices[0].seq < blocked[0].seq,
            "aviso deve anteceder bloqueio"
        );
    }

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn system_stop_all_kills_sessions_and_grandchildren_blocks_tasks_and_notifies() {
    let data_dir = TempDir::new().unwrap();
    let out_tmp = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);

    // Worker gera um processo neto (`sleep 30`) e grava o PID dele num arquivo para verificar zero órfãos.
    let worker_script = repo.join("worker_with_child.py");
    fs::write(
        &worker_script,
        r#"#!/usr/bin/env python3
import os, subprocess, sys, time
child = subprocess.Popen(["sleep", "30"])
with open(os.environ["CHILD_PID_OUT"], "w") as f:
    f.write(str(child.pid))
with open(os.environ["TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
    )
    .unwrap();
    fs::set_permissions(&worker_script, fs::Permissions::from_mode(0o755)).unwrap();

    let lead_script = repo.join("lead.py");
    write_fake_agent(&lead_script);

    let notify_script = data_dir.path().join("notify.py");
    let notify_log = data_dir.path().join("notify.jsonl");
    write_notify_recorder(&notify_script, &notify_log);

    fs::write(
        repo.join("octryx.toml"),
        format!(
            r#"[notify]
command = ["{}", "{{title}}", "{{message}}"]
on = ["escalated", "blocked", "approved"]

[agents.lead_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOK_OUT"]

[agents.worker_fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "TOK_OUT", "CHILD_PID_OUT"]
"#,
            notify_script.display(),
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

    let tok_file = out_tmp.path().join("tok.txt");
    let child_pid_file = out_tmp.path().join("grandchild.pid");
    let path_env = std::env::var("PATH").unwrap_or_default();

    rpc.call(
        METHOD_SESSION_SPAWN,
        serde_json::json!({
            "profile": "lead_fake",
            "role": "lead",
            "workdir": repo,
            "session_id": "lead-stop",
            "env": {
                "PATH": path_env,
                "TOK_OUT": tok_file.display().to_string(),
                "CHILD_PID_OUT": child_pid_file.display().to_string(),
            },
            "cols": 80,
            "rows": 24,
        }),
    )
    .await;
    let lead_tok = wait_for_file(&tok_file).await;

    rpc.call(
        METHOD_AGENT_TASK_CREATE,
        serde_json::json!({
            "token": lead_tok,
            "task": {
                "id": "T-STOP-1",
                "goal": "Testar system.stop_all sem órfãos",
                "acceptance": ["ok"],
                "allowed_paths": ["src/**"],
            }
        }),
    )
    .await;

    fs::write(&tok_file, "").unwrap();
    rpc.call(
        METHOD_AGENT_SPAWN,
        serde_json::json!({
            "token": lead_tok,
            "profile": "worker_fake",
            "task_id": "T-STOP-1",
        }),
    )
    .await;
    let _worker_tok = wait_for_file(&tok_file).await;
    let grandchild_pid: u32 = wait_for_file(&child_pid_file).await.parse().unwrap();

    // Confirma que o neto está vivo antes de stop_all.
    let alive_before = Command::new("kill")
        .args(["-0", &grandchild_pid.to_string()])
        .status()
        .unwrap()
        .success();
    assert!(
        alive_before,
        "processo neto deveria estar vivo antes do stop_all"
    );

    // Dispara kill switch `system.stop_all`.
    let stop_resp = rpc
        .call(
            METHOD_SYSTEM_STOP_ALL,
            serde_json::json!({ "reason": "emergência $(echo nao_executa)" }),
        )
        .await;
    assert!(
        stop_resp.get("error").is_none(),
        "stop_all falhou: {stop_resp:?}"
    );
    let blocked = stop_resp["result"]["blocked_tasks"].as_array().unwrap();
    assert!(blocked.contains(&Value::String("T-STOP-1".into())));

    // Verifica que todas as sessões encerraram e o neto foi morto (zero processos órfãos).
    let list_live = rpc
        .call(
            "session.list",
            serde_json::json!({ "include_exited": false }),
        )
        .await;
    assert!(list_live["result"].as_array().unwrap().is_empty());

    let mut grandchild_dead = false;
    for _ in 0..50 {
        let alive = Command::new("kill")
            .args(["-0", &grandchild_pid.to_string()])
            .status()
            .unwrap()
            .success();
        if !alive {
            grandchild_dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        grandchild_dead,
        "processo neto {grandchild_pid} ficou órfão após stop_all"
    );

    // Verifica task BLOCKED com guardrail: stop_all e notificação sem expansão de shell.
    let t_stop = TaskId::new("T-STOP-1").unwrap();
    let st = daemon.bus().get_task_state(&t_stop).await.unwrap().unwrap();
    assert_eq!(st.status, TaskStatus::Blocked);

    let b_evs = daemon
        .bus()
        .list(
            &SubjectFilter::parse("tasks.T-STOP-1.blocked").unwrap(),
            Some(1),
            5,
        )
        .await
        .unwrap();
    let bp: TaskGuardrailPayload = serde_json::from_value(b_evs[0].event.payload.clone()).unwrap();
    assert_eq!(bp.guardrail, "stop_all");

    let notify_raw = wait_for_file(&notify_log).await;
    let notify_args: Vec<String> =
        serde_json::from_str(notify_raw.lines().next().unwrap()).unwrap();
    assert!(notify_args[0].contains("stop_all"));
    assert_eq!(notify_args[1], "emergência $(echo nao_executa)");

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn substituto_recebe_prazo_inteiro() {
    let data = TempDir::new().unwrap();
    let repo_tmp = TempDir::new().unwrap();
    let repo = repo_tmp.path();
    init_git_repo(repo);
    let script = repo.join("agent.py");
    write_fake_agent(&script);
    fs::write(repo.join("octryx.toml"), format!("[policy]\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n\n[notify]\ncommand = []\n\n[agents.custom]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"TOK_OUT\", \"HOME\"]\n", script.display())).unwrap();
    let clock = Arc::new(ManualClock::new(
        Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap(),
    ));
    let bus: Arc<dyn EventBus> = Arc::new(
        SqliteBus::open_with_clock(data.path().join("octryx.db"), Arc::clone(&clock) as _).unwrap(),
    );
    let daemon = start_daemon_with_bus(
        DaemonConfig {
            data_dir: data.path().to_path_buf(),
            rebuild_projections: false,
        },
        bus,
        Arc::clone(&clock) as _,
    )
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let token_path = data.path().join("token");
    let lead = rpc.call(METHOD_SESSION_SPAWN, serde_json::json!({"profile":"custom", "role":"lead", "workdir":repo, "session_id":"lead-prazo", "env":{"PATH":std::env::var("PATH").unwrap_or_default(), "HOME":data.path(), "TOK_OUT":token_path}, "cols":80, "rows":24})).await;
    assert!(lead.get("error").is_none(), "{lead:?}");
    let token = wait_for_file(&token_path).await;
    let created = rpc.call(METHOD_AGENT_TASK_CREATE, serde_json::json!({"token":token, "task":{"id":"T-PRAZO", "goal":"testar prazo", "acceptance":["ok"], "allowed_paths":["**"], "limits":{"max_rounds":3,"max_minutes":10,"max_total_minutes":30}}})).await;
    assert!(created.get("error").is_none(), "{created:?}");
    fs::write(&token_path, "").unwrap();
    let first = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({"token":token,"profile":"custom","task_id":"T-PRAZO"}),
        )
        .await;
    let first: AgentSpawnResult = serde_json::from_value(first["result"].clone()).unwrap();
    let _ = wait_for_file(&token_path).await;
    clock.advance(ChronoDuration::minutes(9));
    daemon
        .sessions()
        .kill(&first.session_id, Some(100))
        .await
        .unwrap();
    fs::write(&token_path, "").unwrap();
    let replacement = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({"token":token,"profile":"custom","task_id":"T-PRAZO"}),
        )
        .await;
    assert!(replacement.get("error").is_none(), "{replacement:?}");
    let worker = wait_for_file(&token_path).await;
    clock.advance(ChronoDuration::minutes(9));
    let signal = rpc.call(METHOD_TASK_SIGNAL, serde_json::json!({"token":worker,"signal":{"kind":"progress","note":"ainda no prazo"}})).await;
    assert!(signal.get("error").is_none(), "{signal:?}");
    clock.advance(ChronoDuration::minutes(2));
    let signal = rpc.call(METHOD_TASK_SIGNAL, serde_json::json!({"token":worker,"signal":{"kind":"progress","note":"prazo esgotado"}})).await;
    assert!(
        [ERR_GUARDRAIL, -32001].contains(&signal["error"]["code"].as_i64().unwrap_or_default()),
        "{signal:?}"
    );
    daemon.shutdown().await.unwrap();
}

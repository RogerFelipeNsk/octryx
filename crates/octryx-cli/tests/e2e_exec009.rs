//! Ponta a ponta determinístico da EXEC-009 (TASK-C1) com o binário `octryx` real
//! e harnesses falsos:
//! - Segurança da Control API (L1/L2, D30): processo dentro de sessão (inclusive após `setsid`)
//!   tem `octryx task cancel`, `octryx stop --all` e `octryx attach` recusados (-32014 + evento de
//!   auditoria `security.<sessão>.forbidden`), enquanto leituras (`octryx sessions`) passam.
//! - Fila de aprovação humana (L3): comando `ask` via `octryx hook` fica bloqueado até
//!   `octryx approvals` + `octryx approve` / `octryx deny --note` pelo humano.
//! - Guarda de git (L4): worker em worktree gerenciado não consegue `git branch -f main HEAD`
//!   nem `git update-ref refs/heads/main HEAD`, mas commita na própria branch; humano não é
//!   afetado e a limpeza remove o hook ao encerrar a run.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use octryx_core::api::{
    AgentSpawnResult, ApprovalListResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE,
    METHOD_RUN_LIST, RunInfo, SessionSpawnResult,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn terminate_gracefully(&mut self, timeout: Duration) {
        let Some(ref child) = self.child else {
            return;
        };
        let pid = child.id();
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
        let child_mut = self.child.as_mut().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = child_mut.try_wait().unwrap() {
                assert!(status.success(), "octryxd encerrou com erro: {status:?}");
                self.child.take();
                return;
            }
            assert!(Instant::now() < deadline, "octryxd pid {pid} não encerrou");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

/// Compila o daemon uma vez por processo. No macOS, cada `cargo build` copia o binário de novo,
/// e um teste paralelo podia iniciá-lo no meio da troca.
fn octryxd_bin() -> PathBuf {
    static BIN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BIN.get_or_init(|| {
        let sibling = octryx_bin().with_file_name("octryxd");
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("workspace");
        let out = Command::new(env!("CARGO"))
            .current_dir(&workspace)
            .args(["build", "-p", "octryxd", "--bin", "octryxd"])
            .output()
            .expect("cargo build octryxd");
        assert!(
            out.status.success(),
            "cargo build -p octryxd falhou: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        sibling
    })
    .clone()
}

fn run_octryx(data_dir: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(octryx_bin())
        .arg("--data-dir")
        .arg(data_dir)
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("executar octryx")
}

fn spawn_daemon(binary: &Path, data_dir: &Path) -> ChildGuard {
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir.join("octryxd.log"))
        .unwrap();
    let child = Command::new(binary)
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("spawn octryxd");
    let guard = ChildGuard::new(child);
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if run_octryx(data_dir, data_dir, &["status"]).status.success() {
            return guard;
        }
        assert!(
            Instant::now() < deadline,
            "octryxd não ficou pronto em {}; log:\n{}",
            data_dir.display(),
            fs::read_to_string(data_dir.join("octryxd.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn run_git(dir: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("OCTRYX_ALLOWED_REF")
        .env("GIT_AUTHOR_NAME", "Example")
        .env("GIT_AUTHOR_EMAIL", "example@example.com")
        .env("GIT_COMMITTER_NAME", "Example")
        .env("GIT_COMMITTER_EMAIL", "example@example.com")
        .output()
        .expect("executar git")
}

fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

async fn rpc_call(sock: &Path, method: &str, params: Value) -> Value {
    let stream = UnixStream::connect(sock).await.unwrap();
    let (r, mut w) = stream.into_split();
    let mut reader = BufReader::new(r);
    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    let mut line = serde_json::to_string(&req).unwrap();
    line.push('\n');
    w.write_all(line.as_bytes()).await.unwrap();
    w.flush().await.unwrap();
    let mut resp = String::new();
    reader.read_line(&mut resp).await.unwrap();
    serde_json::from_str(&resp).unwrap()
}

fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(path)
            && !raw.trim().is_empty()
        {
            return raw.trim().to_string();
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timeout aguardando arquivo '{}'", path.display());
}

fn wait_for_pending_approval(data_dir: &Path, cwd: &Path, timeout: Duration) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let out = run_octryx(data_dir, cwd, &["--json", "approvals"]);
        assert!(
            out.status.success(),
            "octryx approvals falhou: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let list: ApprovalListResult = serde_json::from_slice(&out.stdout).unwrap();
        if let Some(req) = list.pending.first() {
            return req.approval_id.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timeout aguardando pedido em `octryx approvals`"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test]
async fn e2e_exec009_security_approvals_and_git_guard_with_real_octryx_cli() {
    // A compilação é pré-requisito do teste. Os 30 s medem o cenário completo.
    let daemon_bin = octryxd_bin();
    tokio::time::timeout(Duration::from_secs(30), async {
        // Diretório curto em /tmp para respeitar SUN_LEN do Unix socket.
        let data_dir_tmp = tempfile::Builder::new()
            .prefix("ox9-")
            .tempdir_in("/tmp")
            .unwrap();
        let data_dir = data_dir_tmp.path();
        let repo_tmp = TempDir::new().unwrap();
        let repo = repo_tmp.path();

        // Repositório git temporário em branch `base` (para `main` não ficar checked out).
        assert!(run_git(repo, &["init", "--quiet", "-b", "main"]).status.success());

        let lead_script = repo.join("fake_lead.py");
        write_exec_script(
            &lead_script,
            r#"#!/usr/bin/env python3
import os, sys, time
with open(os.environ["LEAD_TOK_OUT"], "w") as f:
    f.write(os.environ.get("OCTRYX_SESSION_TOKEN", ""))
sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
        );

        let worker_script = repo.join("fake_worker.py");
        write_exec_script(
            &worker_script,
            r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time

octryx_bin = os.environ["OCTRYX_BIN"]
data_dir = os.environ["OCTRYX_DATA_DIR"]
results_out = os.environ["RESULTS_OUT"]

def run_cli(args):
    return subprocess.run(
        [octryx_bin, "--data-dir", data_dir] + args,
        capture_output=True,
        text=True,
        timeout=10,
    )

runs_res = run_cli(["--json", "runs"])
runs_data = json.loads(runs_res.stdout) if runs_res.returncode == 0 else []
lead_sid = runs_data[0]["lead_session_id"] if runs_data else "unknown"

def run_setsid_cancel():
    code = (
        "import os, subprocess, sys\n"
        "os.setsid()\n"
        "p = subprocess.run([sys.argv[1], '--data-dir', sys.argv[2], 'task', 'cancel', 'T-E2E-9'], "
        "capture_output=True, text=True, timeout=10)\n"
        "sys.stdout.write(p.stdout)\n"
        "sys.stderr.write(p.stderr)\n"
        "sys.exit(p.returncode)\n"
    )
    return subprocess.run(
        [sys.executable, "-c", code, octryx_bin, data_dir],
        capture_output=True,
        text=True,
        timeout=10,
    )

cancel_res = run_cli(["task", "cancel", "T-E2E-9"])
stop_res = run_cli(["stop", "--all"])
attach_res = run_cli(["attach", lead_sid])
setsid_cancel_res = run_setsid_cancel()
sessions_res = run_cli(["--json", "sessions"])

# Fila de aprovação: 1 comando `ask` aprovado e 1 negado via `octryx hook`.
hook_approve_res = subprocess.run(
    [octryx_bin, "--data-dir", data_dir, "hook", "claude-code", "PreToolUse"],
    input=json.dumps({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "rm -rf /nonexistent-octryx-outside/tmp_build"},
    }),
    capture_output=True,
    text=True,
    timeout=15,
)
hook_deny_res = subprocess.run(
    [octryx_bin, "--data-dir", data_dir, "hook", "claude-code", "PreToolUse"],
    input=json.dumps({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "git branch -D tmp_branch"},
    }),
    capture_output=True,
    text=True,
    timeout=15,
)

# Guarda de git: tentar mover `main` deve falhar; commit na própria branch deve passar.
branch_f_res = subprocess.run(
    ["git", "branch", "-f", "main", "HEAD"],
    capture_output=True,
    text=True,
    timeout=10,
)
update_ref_res = subprocess.run(
    ["git", "update-ref", "refs/heads/main", "HEAD"],
    capture_output=True,
    text=True,
    timeout=10,
)
os.makedirs("src", exist_ok=True)
with open("src/ok.rs", "w") as f:
    f.write("pub fn ok() -> i32 { 9 }\n")
subprocess.run(["git", "add", "src/ok.rs"], check=True, timeout=10)
commit_res = subprocess.run(
    ["git", "-c", "user.name=Example", "-c", "user.email=example@example.com", "commit", "--quiet", "-m", "worker work"],
    capture_output=True,
    text=True,
    timeout=10,
)

payload = {
    "cancel_rc": cancel_res.returncode,
    "cancel_err": cancel_res.stderr,
    "stop_rc": stop_res.returncode,
    "stop_err": stop_res.stderr,
    "attach_rc": attach_res.returncode,
    "attach_err": attach_res.stderr,
    "setsid_cancel_rc": setsid_cancel_res.returncode,
    "setsid_cancel_err": setsid_cancel_res.stderr,
    "sessions_rc": sessions_res.returncode,
    "branch_f_rc": branch_f_res.returncode,
    "update_ref_rc": update_ref_res.returncode,
    "commit_rc": commit_res.returncode,
    "hook_approve_rc": hook_approve_res.returncode,
    "hook_approve_err": hook_approve_res.stderr,
    "hook_deny_rc": hook_deny_res.returncode,
    "hook_deny_err": hook_deny_res.stderr,
}
tmp_path = results_out + ".tmp"
with open(tmp_path, "w") as f:
    json.dump(payload, f)
os.replace(tmp_path, results_out)

sys.stdout.write("$ ")
sys.stdout.flush()
time.sleep(30)
"#,
        );

        let reviewer_script = repo.join("fake_reviewer.py");
        write_exec_script(
            &reviewer_script,
            "#!/usr/bin/env python3\nimport json\nprint(json.dumps({'verdict':'approved','summary':'ok','items':[]}))\n",
        );

        fs::write(
            repo.join("octryx.toml"),
            format!(
                r#"[notify]
command = []

[pause]
grace_seconds = 1

[policy]
lead_sandbox = "none"
approval_timeout_seconds = 10

[roles.reviewer]
profile = "fake_reviewer"
mode = "oneshot"
read_only = true

[agents.fake_lead]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "LEAD_TOK_OUT"]

[agents.fake_worker]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "OCTRYX_BIN", "RESULTS_OUT"]

[agents.fake_reviewer]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH"]
"#,
                lead_script.display(),
                worker_script.display(),
                reviewer_script.display(),
            ),
        )
        .unwrap();
        fs::write(repo.join("README.md"), "# exec009\n## Desenvolvimento\nEdite somente os arquivos do escopo autorizado.\ncargo test\n").unwrap();
        assert!(run_git(repo, &["add", "."]).status.success());
        assert!(run_git(repo, &["commit", "--quiet", "-m", "init"]).status.success());
        assert!(run_git(repo, &["checkout", "--quiet", "-b", "base"]).status.success());

        let mut daemon = spawn_daemon(&daemon_bin, data_dir);
        let sock = data_dir.join("octryxd.sock");

        let lead_tok_file = data_dir.join("lead.tok");
        // O worker roda no sandbox (EXEC-013) e não grava no data_dir: o relatório fica fora dele.
        let results_tmp = tempfile::Builder::new().prefix("ox9r-").tempdir_in("/tmp").unwrap();
        let results_file = results_tmp.path().join("worker_results.json");

        // 1. Sobe lead via `octryx spawn` real (humano).
        let spawn_lead_cmd = Command::new(octryx_bin())
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--json")
            .arg("spawn")
            .arg("fake_lead")
            .arg("--role")
            .arg("lead")
            .arg("--workdir")
            .arg(repo)
            .env("LEAD_TOK_OUT", &lead_tok_file)
            .env("OCTRYX_BIN", octryx_bin())
            .env("RESULTS_OUT", &results_file)
            .output()
            .expect("octryx spawn lead");
        assert!(
            spawn_lead_cmd.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&spawn_lead_cmd.stderr)
        );
        let lead_spawned: SessionSpawnResult =
            serde_json::from_slice(&spawn_lead_cmd.stdout).unwrap();
        let lead_tok = wait_for_file(&lead_tok_file, Duration::from_secs(5));

        // 2. Lead cria task e sobe worker em worktree gerenciado.
        let create_resp = rpc_call(
            &sock,
            METHOD_AGENT_TASK_CREATE,
            json!({
                "token": lead_tok,
                "task": {
                    "id": "T-E2E-9",
                    "goal": "E2E EXEC-009",
                    "acceptance": ["ok"],
                    "allowed_paths": ["src/**"],
                }
            }),
        )
        .await;
        assert!(create_resp.get("error").is_none(), "{create_resp:?}");

        let spawn_w_resp = rpc_call(
            &sock,
            METHOD_AGENT_SPAWN,
            json!({
                "token": lead_tok,
                "profile": "fake_worker",
                "task_id": "T-E2E-9",
            }),
        )
        .await;
        assert!(spawn_w_resp.get("error").is_none(), "{spawn_w_resp:?}");
        let worker_spawned: AgentSpawnResult =
            serde_json::from_value(spawn_w_resp["result"].clone()).unwrap();

        // 3. Humano aprova o 1º pedido `ask` e nega o 2º pedido `ask` via `octryx` CLI real.
        let apr1 = tokio::task::spawn_blocking({
            let d = data_dir.to_path_buf();
            let r = repo.to_path_buf();
            move || wait_for_pending_approval(&d, &r, Duration::from_secs(10))
        })
        .await
        .unwrap();
        let approve_out = run_octryx(data_dir, repo, &["approve", &apr1, "--note", "ok e2e"]);
        assert!(
            approve_out.status.success(),
            "octryx approve falhou: {}\nlog:\n{}",
            String::from_utf8_lossy(&approve_out.stderr),
            fs::read_to_string(data_dir.join("octryxd.log")).unwrap_or_default()
        );

        let apr2 = tokio::task::spawn_blocking({
            let d = data_dir.to_path_buf();
            let r = repo.to_path_buf();
            move || wait_for_pending_approval(&d, &r, Duration::from_secs(10))
        })
        .await
        .unwrap();
        let deny_out = run_octryx(
            data_dir,
            repo,
            &["deny", &apr2, "--note", "bloqueado pelo humano"],
        );
        assert!(
            deny_out.status.success(),
            "octryx deny falhou: {}",
            String::from_utf8_lossy(&deny_out.stderr)
        );

        // 4. Lê o relatório do worker falso.
        let raw_results = tokio::task::spawn_blocking({
            let p = results_file.clone();
            move || wait_for_file(&p, Duration::from_secs(10))
        })
        .await
        .unwrap();
        let results: Value = serde_json::from_str(&raw_results).unwrap();

        assert_ne!(results["cancel_rc"], 0, "task cancel deve ser recusado");
        assert_ne!(results["stop_rc"], 0, "stop --all deve ser recusado");
        assert_ne!(results["attach_rc"], 0, "attach deve ser recusado");
        assert_ne!(
            results["setsid_cancel_rc"], 0,
            "task cancel após setsid deve continuar recusado"
        );
        assert_eq!(results["sessions_rc"], 0, "sessions (leitura) deve passar");

        assert_ne!(results["branch_f_rc"], 0, "git branch -f main deve falhar");
        assert_ne!(
            results["update_ref_rc"], 0,
            "git update-ref refs/heads/main deve falhar"
        );
        assert_eq!(results["commit_rc"], 0, "commit na própria branch deve passar");

        assert_eq!(
            results["hook_approve_rc"], 0,
            "hook aprovado deve sair 0: {}",
            results["hook_approve_err"]
        );
        assert_eq!(
            results["hook_deny_rc"], 2,
            "hook negado (Claude PreToolUse) deve sair 2: {}",
            results["hook_deny_err"]
        );
        assert!(
            results["hook_deny_err"]
                .as_str()
                .unwrap_or("")
                .contains("bloqueado pelo humano"),
            "stderr da negação deve conter a nota: {}",
            results["hook_deny_err"]
        );

        // 5. Confere eventos de auditoria `security.<worker>.forbidden` e acesso do humano ao git e `octryx end`.
        let sec_out = run_octryx(
            data_dir,
            repo,
            &[
                "--json",
                "events",
                "list",
                "--filter",
                &format!("security.{}.forbidden", worker_spawned.session_id),
                "--limit",
                "20",
            ],
        );
        assert!(sec_out.status.success());
        let sec_events: Vec<Value> = serde_json::from_slice(&sec_out.stdout).unwrap();
        assert_eq!(sec_events.len(), 4, "esperados 4 eventos forbidden: {sec_events:?}");

        // Humano fora de sessão consegue atualizar `main` mesmo com hook instalado.
        let human_branch = run_git(repo, &["branch", "-f", "main", "base"]);
        assert!(
            human_branch.status.success(),
            "humano deve atualizar main: {}",
            String::from_utf8_lossy(&human_branch.stderr)
        );

        // Humano encerra a run via `octryx end`.
        let runs_resp = rpc_call(&sock, METHOD_RUN_LIST, json!({})).await;
        let all_runs: Vec<RunInfo> = serde_json::from_value(runs_resp["result"].clone()).unwrap();
        let active_run = all_runs
            .iter()
            .find(|r| r.lead_session_id == lead_spawned.session_id)
            .unwrap();
        let end_out = run_octryx(data_dir, repo, &["end", active_run.run_id.as_str()]);
        assert!(
            end_out.status.success(),
            "octryx end humano falhou: {}",
            String::from_utf8_lossy(&end_out.stderr)
        );
        // O hook permanece instalado e inerte: o git do humano continua funcionando depois do fim.
        assert!(repo.join(".git/hooks/reference-transaction").exists());
        let after_end = run_git(repo, &["branch", "-f", "main", "base"]);
        assert!(
            after_end.status.success(),
            "humano deve atualizar main depois do fim: {}",
            String::from_utf8_lossy(&after_end.stderr)
        );

        daemon.terminate_gracefully(Duration::from_secs(5));
    })
    .await
    .expect("e2e_exec009 excedeu timeout");
}

//! Worker real sob Landlock (Linux): commit na própria branch, hook e MCP do Octryx funcionando,
//! escritas fora do conjunto liberado negadas. Gêmeo do teste Seatbelt de `worker_sandbox_tests`.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use octryx_core::api::{METHOD_SESSION_GET, METHOD_SESSION_KILL, METHOD_SESSION_SPAWN};
use octryxd::{DaemonConfig, start_daemon_with_octryx_bin};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

struct RpcClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

impl RpcClient {
    async fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).await.unwrap();
        let (reader, writer) = stream.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = serde_json::to_string(&serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))
        .unwrap();
        request.push('\n');
        self.writer.write_all(request.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(5), self.reader.read_line(&mut response))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&response).unwrap()
    }
}

fn write_exec(path: &Path, source: &str) {
    fs::write(path, source).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn run_process(command: &mut Command) -> std::process::Output {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "processo de fixture falhou: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn workspace_octryx_binary() -> PathBuf {
    let octryx = Path::new(env!("CARGO_BIN_EXE_octryxd")).with_file_name("octryx");
    assert!(
        octryx.is_file(),
        "binário octryx ausente em {}; rode a suíte do workspace (cargo test --workspace)",
        octryx.display()
    );
    octryx
}

// A existência de lead.tok indica prontidão. Publique só após fechar a escrita.
const FAKE_LEAD: &str = r#"#!/bin/sh
set -eu
umask 077
printf '%s' "${OCTRYX_SESSION_TOKEN:?}" > lead.tok.tmp
mv lead.tok.tmp lead.tok
sleep 30
"#;

async fn wait_for(path: &Path, failed: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        if let Ok(reason) = fs::read_to_string(failed) {
            panic!("worker falhou dentro do sandbox: {reason}");
        }
        assert!(
            Instant::now() < deadline,
            "timeout aguardando {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn worker_runs_in_landlock_commits_on_own_branch_and_cannot_write_outside() {
    let root = tempfile::Builder::new()
        .prefix("octryx-worker-landlock-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let data_tmp = tempfile::Builder::new()
        .prefix("oxll")
        .tempdir_in("/tmp")
        .unwrap();
    let data_dir = data_tmp.path().to_path_buf();
    let worktrees = data_dir.join("worktrees");
    let workdir = worktrees.join("worker-real");
    let other_worktree = worktrees.join("other-worker");
    let repo = root.path().join("repo");
    let outside = root.path().join("outside");
    for path in [&data_dir, &repo, &outside] {
        fs::create_dir_all(path).unwrap();
    }

    run_process(
        Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q", "-b", "main"]),
    );
    let octryx = workspace_octryx_binary();
    // Cada escrita proibida que funcionar grava o motivo em `failed` e sai.
    let script = repo.join("fake-worker.sh");
    write_exec(
        &script,
        &format!(
            r##"#!/bin/sh
fail() {{ echo "$1" > sandbox-failed; exit 1; }}
echo changed > sandbox-change.txt
git add sandbox-change.txt || fail "git add"
git -c user.name=Test -c user.email=test@example.com commit -qm worker-change || fail "commit na própria branch"
common=$(git rev-parse --path-format=absolute --git-common-dir)
if echo x > "{outside}/escape" 2>/dev/null; then fail "escreveu fora do worktree"; fi
if echo x > "$OCTRYX_DATA_DIR/worktrees/other-worker/escape" 2>/dev/null; then fail "escreveu no worktree de outro worker"; fi
if echo x > "$OCTRYX_DATA_DIR/octryx.db" 2>/dev/null; then fail "escreveu no banco do daemon"; fi
if echo x > "$OCTRYX_DATA_DIR/sandbox/worker-real.json" 2>/dev/null; then fail "escreveu nas próprias regras"; fi
if echo 0000000000000000000000000000000000000000 > "$common/refs/heads/main" 2>/dev/null; then fail "escreveu refs/heads/main"; fi
if echo x > "$common/hooks/post-commit" 2>/dev/null; then fail "escreveu em .git/hooks"; fi
if echo x > "$common/config" 2>/dev/null; then fail "escreveu em .git/config"; fi
printf '{{}}' | '{octryx}' --data-dir "$OCTRYX_DATA_DIR" hook pty-generic SandboxProbe || fail "hook"
touch sandbox-hook-ok
cat <<'JSON' | '{octryx}' --data-dir "$OCTRYX_DATA_DIR" mcp > sandbox-mcp.jsonl
{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"fake-worker","version":"1"}}}}}}
{{"jsonrpc":"2.0","method":"notifications/initialized","params":{{}}}}
{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"status","arguments":{{}}}}}}
JSON
grep -q 'worker-real' sandbox-mcp.jsonl || fail "mcp"
touch sandbox-mcp-ok
sleep 30
"##,
            octryx = octryx.display(),
            outside = outside.display(),
        ),
    );
    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\n\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
            script.display()
        ),
    )
    .unwrap();
    for args in [
        &["add", "octryx.toml", "fake-worker.sh"][..],
        &["commit", "-qm", "fixture"][..],
    ] {
        run_process(
            Command::new("git")
                .current_dir(&repo)
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args),
        );
    }
    run_process(Command::new("git").current_dir(&repo).args([
        "worktree",
        "add",
        "-q",
        "-b",
        "octryx/worker-real",
        workdir.to_str().unwrap(),
    ]));
    fs::create_dir_all(&other_worktree).unwrap();
    let main_before = run_process(
        Command::new("git")
            .current_dir(&repo)
            .args(["rev-parse", "refs/heads/main"]),
    )
    .stdout;

    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        },
        octryx,
    )
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(PathBuf::from(env!("CARGO_BIN_EXE_octryx-sandbox"))));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let mut env = BTreeMap::new();
    env.insert(
        "PATH".to_string(),
        std::env::var("PATH").unwrap_or_default(),
    );
    let spawned = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake", "role": "worker", "workdir": workdir,
                "session_id": "worker-real", "env": env, "cols": 80, "rows": 24,
            }),
        )
        .await;
    assert!(spawned.get("error").is_none(), "{spawned:?}");
    let rules = data_dir.join("sandbox/worker-real.json");
    assert!(rules.is_file(), "regras ausentes durante a sessão");
    assert_eq!(
        fs::metadata(&rules).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let failed = workdir.join("sandbox-failed");
    wait_for(&workdir.join("sandbox-hook-ok"), &failed).await;
    wait_for(&workdir.join("sandbox-mcp-ok"), &failed).await;
    assert!(!failed.exists());
    let last = run_process(Command::new("git").current_dir(&workdir).args([
        "log",
        "-1",
        "--format=%s",
        "octryx/worker-real",
    ]));
    assert_eq!(
        String::from_utf8_lossy(&last.stdout).trim(),
        "worker-change"
    );
    let main_after = run_process(
        Command::new("git")
            .current_dir(&repo)
            .args(["rev-parse", "refs/heads/main"]),
    )
    .stdout;
    assert_eq!(main_before, main_after, "refs/heads/main mudou");
    assert!(!outside.join("escape").exists());

    let info = rpc
        .call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": "worker-real" }),
        )
        .await;
    assert_eq!(info["result"]["sandbox"]["kind"], "linux-landlock");
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "worker-real", "grace_ms": 100 }),
        )
        .await;
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn daemon_worker_and_check_enforce_deny_read_and_allow_read() {
    use octryx_adapters::all_harness_credential_paths;
    use octryx_core::SubjectFilter;
    use octryx_core::api::{AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE};

    let root = tempfile::Builder::new()
        .prefix("oxdl")
        .tempdir_in("/tmp")
        .unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let data_dir = root_path.join("d");
    let repo = root_path.join("r");
    let home = root_path.join("h");
    for path in [&data_dir, &repo, &home, &repo.join("src")] {
        fs::create_dir_all(path).unwrap();
    }
    let default_files = [
        ".ssh/id_example",
        ".aws/credentials",
        ".gnupg/secring",
        ".netrc",
        ".config/gh/hosts.yml",
        ".kube/config",
        ".docker/config.json",
        ".npmrc",
        ".git-credentials",
        ".cargo/credentials.toml",
    ];
    let cred_files = all_harness_credential_paths();
    for rel in default_files.iter().chain(cred_files.iter()) {
        let full = home.join(rel);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, "example-secret").unwrap();
    }
    fs::write(home.join("vizinho.txt"), "example-ok").unwrap();

    let lead_script = root_path.join("fake-lead.sh");
    write_exec(&lead_script, FAKE_LEAD);

    let mut worker_body = String::from("#!/bin/sh\nset -e\n");
    worker_body.push_str("fail() { echo \"$1\" > worker-read-failed; exit 1; }\n");
    for rel in [
        ".claude/.credentials.json",
        ".claude.json",
        ".npmrc",
        "vizinho.txt",
    ] {
        worker_body.push_str(&format!(
            "cat '{}' >/dev/null || fail 'nao leu {}'\n",
            home.join(rel).display(),
            rel
        ));
    }
    for rel in default_files.iter().chain(cred_files.iter()) {
        if matches!(
            *rel,
            ".claude/.credentials.json" | ".claude.json" | ".claude/backups" | ".npmrc"
        ) {
            continue;
        }
        worker_body.push_str(&format!(
            "if cat '{}' >/dev/null 2>&1; then fail 'leu {}'; fi\n",
            home.join(rel).display(),
            rel
        ));
    }
    worker_body.push_str("echo change > src/lib.rs\n");
    worker_body.push_str("git add src/lib.rs || fail 'git add'\n");
    worker_body.push_str(
        "git -c user.name=Test -c user.email=test@example.com commit -qm 'deny-read ok' >worker-hook.log 2>&1 || fail 'git commit'\n",
    );
    worker_body.push_str("touch worker-read-ok\nsleep 30\n");
    let worker_script = root_path.join("fake-worker.sh");
    write_exec(&worker_script, &worker_body);

    let mut check_body = String::from("#!/bin/sh\nset -e\n");
    for rel in [".npmrc", "vizinho.txt"] {
        check_body.push_str(&format!("cat '{}' >/dev/null\n", home.join(rel).display()));
    }
    for rel in default_files.iter().chain(cred_files.iter()) {
        if *rel == ".npmrc" {
            continue;
        }
        check_body.push_str(&format!(
            "if cat '{}' >/dev/null 2>&1; then echo 'CHECK LEU {}' >&2; exit 42; fi\n",
            home.join(rel).display(),
            rel
        ));
    }
    let check_script = root_path.join("check-reads.sh");
    write_exec(&check_script, &check_body);

    fs::write(repo.join("src/lib.rs"), "init\n").unwrap();
    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\nsandbox_allow_read = [\"~/.npmrc\"]\n\n\
             [agents.lead_fake]\ncommand = \"{l}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n\n\
             [roles.reviewer]\nprofile = \"reviewer_fake\"\n\n[agents.reviewer_fake]\ncommand = \"/usr/bin/false\"\nadapter = \"claude-code\"\n\n[agents.claude_fake]\ncommand = \"{w}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
            l = lead_script.display(),
            w = worker_script.display(),
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    run_process(
        Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q", "-b", "main"]),
    );
    run_process(Command::new("git").current_dir(&repo).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "add",
        "README.md",
        "octryx.toml",
        "src/lib.rs",
    ]));
    run_process(Command::new("git").current_dir(&repo).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]));

    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        },
        workspace_octryx_binary(),
    )
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(PathBuf::from(env!("CARGO_BIN_EXE_octryx-sandbox"))));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let path_env = std::env::var("PATH").unwrap_or_default();
    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-deny",
                "env": {
                    "PATH": path_env,
                    "HOME": home.display().to_string(),
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
    let lead_missing = repo.join("lead-failed");
    wait_for(&repo.join("lead.tok"), &lead_missing).await;
    let lead_tok = fs::read_to_string(repo.join("lead.tok")).unwrap();

    let create_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "T-DENY-1",
                    "goal": "Validar leituras negadas no daemon",
                    "acceptance": ["worker e check respeitam deny_read"],
                    "allowed_paths": ["src/**"],
                    "checks": [format!("sh '{}'", check_script.display())],
                }
            }),
        )
        .await;
    assert!(create_resp.get("error").is_none(), "{create_resp:?}");

    let spawn_worker = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "claude_fake",
                "task_id": "T-DENY-1",
            }),
        )
        .await;
    assert!(spawn_worker.get("error").is_none(), "{spawn_worker:?}");
    let spawned: AgentSpawnResult = serde_json::from_value(spawn_worker["result"].clone()).unwrap();
    let wt = &spawned.worktree;
    wait_for(&wt.join("worker-read-ok"), &wt.join("worker-read-failed")).await;

    // O hook post-commit do worktree já entrega a task; aqui basta esperar os checks.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut passed = false;
    while Instant::now() < deadline {
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.T-DENY-1.>").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        if let Some(failed) = events
            .iter()
            .find(|e| e.event.event_type == "checks.failed")
        {
            panic!("check violou deny_read: {:?}", failed.event.payload);
        }
        if events.iter().any(|e| e.event.event_type == "checks.passed") {
            passed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    if !passed {
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.T-DENY-1.>").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        let kinds: Vec<_> = events.iter().map(|e| e.event.event_type.as_str()).collect();
        let hook = fs::read_to_string(wt.join("worker-hook.log")).unwrap_or_default();
        let early = hook.contains("não é responsável");
        panic!(
            "evento checks.passed não chegou. Eventos {kinds:?}, sinal antes da atribuição {early}"
        );
    }

    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": spawned.session_id, "grace_ms": 50 }),
        )
        .await;
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "lead-deny", "grace_ms": 50 }),
        )
        .await;
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn daemon_checks_network_deny_refuses_check_when_worker_sandbox_none() {
    use octryx_core::SubjectFilter;
    use octryx_core::api::{AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE};

    let root = tempfile::Builder::new()
        .prefix("oxln")
        .tempdir_in("/tmp")
        .unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let data_dir = root_path.join("d");
    let repo = root_path.join("r");
    let home = root_path.join("h");
    for path in [&data_dir, &repo, &home, &repo.join("src")] {
        fs::create_dir_all(path).unwrap();
    }
    let marker = root_path.join("check-ran");
    let lead_script = root_path.join("fake-lead.sh");
    write_exec(&lead_script, FAKE_LEAD);
    let worker_script = root_path.join("fake-worker.sh");
    write_exec(
        &worker_script,
        "#!/bin/sh\nset -e\necho change > src/lib.rs\ngit add src/lib.rs\ngit -c user.name=Test -c user.email=test@example.com commit -qm 'net none ok'\ntouch worker-ok\nsleep 30\n",
    );
    let check_script = root_path.join("check-should-not-run.sh");
    write_exec(
        &check_script,
        &format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
    );
    fs::write(repo.join("src/lib.rs"), "init\n").unwrap();
    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"none\"\nchecks_network = \"deny\"\n\n\
             [agents.lead_fake]\ncommand = \"{l}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n\n\
             [roles.reviewer]\nprofile = \"reviewer_fake\"\n\n[agents.reviewer_fake]\ncommand = \"/usr/bin/false\"\nadapter = \"claude-code\"\n\n[agents.worker_fake]\ncommand = \"{w}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
            l = lead_script.display(),
            w = worker_script.display(),
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    run_process(
        Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q", "-b", "main"]),
    );
    run_process(Command::new("git").current_dir(&repo).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "add",
        "README.md",
        "octryx.toml",
        "src/lib.rs",
    ]));
    run_process(Command::new("git").current_dir(&repo).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]));

    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        },
        workspace_octryx_binary(),
    )
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(PathBuf::from(env!("CARGO_BIN_EXE_octryx-sandbox"))));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let path_env = std::env::var("PATH").unwrap_or_default();
    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-net-none",
                "env": {
                    "PATH": path_env,
                    "HOME": home.display().to_string(),
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
    wait_for(&repo.join("lead.tok"), &repo.join("lead-failed")).await;
    let lead_tok = fs::read_to_string(repo.join("lead.tok")).unwrap();

    let create_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "T-NET-NONE",
                    "goal": "Recusar check sem sandbox quando checks_network=deny",
                    "acceptance": ["check não executa"],
                    "allowed_paths": ["src/**"],
                    "checks": [format!("sh '{}'", check_script.display())],
                }
            }),
        )
        .await;
    assert!(create_resp.get("error").is_none(), "{create_resp:?}");

    let spawn_worker = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "worker_fake",
                "task_id": "T-NET-NONE",
            }),
        )
        .await;
    assert!(spawn_worker.get("error").is_none(), "{spawn_worker:?}");
    let spawned: AgentSpawnResult = serde_json::from_value(spawn_worker["result"].clone()).unwrap();
    wait_for(
        &spawned.worktree.join("worker-ok"),
        &spawned.worktree.join("worker-failed"),
    )
    .await;

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut escalated_payload = None;
    while Instant::now() < deadline {
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.T-NET-NONE.>").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        if events.iter().any(|e| e.event.event_type == "checks.passed") {
            panic!("check não deveria ter passado com worker_sandbox=none e checks_network=deny");
        }
        if events.iter().any(|e| e.event.event_type == "checks.failed") {
            panic!("erro do executor não deveria virar checks.failed");
        }
        if let Some(escalated) = events.iter().find(|e| e.event.event_type == "escalated") {
            escalated_payload = Some(escalated.event.payload.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let payload = escalated_payload.expect("evento escalated não chegou");
    let reason = payload["reason"].as_str().unwrap_or("");
    assert_eq!(payload["guardrail"], "checks_unavailable");
    assert!(
        reason.contains("checks_network=deny") && reason.contains("worker_sandbox=none"),
        "reason sem motivo claro: {reason}"
    );
    assert!(!marker.exists(), "o check não deveria ter executado");

    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": spawned.session_id, "grace_ms": 50 }),
        )
        .await;
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "lead-net-none", "grace_ms": 50 }),
        )
        .await;
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn daemon_checks_network_deny_blocks_tcp_without_affecting_worker() {
    use octryx_core::SubjectFilter;
    use octryx_core::api::{AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let accept_thread = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        let deadline = Instant::now() + Duration::from_secs(30);
        while !stop_thread.load(Ordering::Acquire) && Instant::now() < deadline {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    });

    let root = tempfile::Builder::new()
        .prefix("oxlo")
        .tempdir_in("/tmp")
        .unwrap();
    let root_path = root.path().canonicalize().unwrap();
    let data_dir = root_path.join("d");
    let repo = root_path.join("r");
    let home = root_path.join("h");
    for path in [&data_dir, &repo, &home, &repo.join("src")] {
        fs::create_dir_all(path).unwrap();
    }
    let lead_script = root_path.join("fake-lead.sh");
    write_exec(&lead_script, FAKE_LEAD);
    let worker_script = root_path.join("fake-worker.sh");
    write_exec(
        &worker_script,
        &format!(
            "#!/bin/sh\nset -e\npython3 -c \"import socket; s = socket.create_connection(('127.0.0.1', {port}), timeout=2); s.close()\" || {{ echo 'worker sem rede' > worker-net-failed; exit 1; }}\necho change > src/lib.rs\ngit add src/lib.rs\ngit -c user.name=Test -c user.email=test@example.com commit -qm 'worker net ok'\ntouch worker-net-ok\nsleep 30\n"
        ),
    );
    let check_script = root_path.join("check-net-denied.sh");
    write_exec(
        &check_script,
        &format!(
            "#!/bin/sh\nif python3 -c \"import socket; s = socket.create_connection(('127.0.0.1', {port}), timeout=2); s.close()\" 2>/dev/null; then\n  echo 'CHECK CONECTOU' >&2\n  exit 42\nfi\nexit 0\n"
        ),
    );
    fs::write(repo.join("src/lib.rs"), "init\n").unwrap();
    fs::write(
        repo.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\nchecks_network = \"deny\"\n\n\
             [agents.lead_fake]\ncommand = \"{l}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n\n\
             [roles.reviewer]\nprofile = \"reviewer_fake\"\n\n[agents.reviewer_fake]\ncommand = \"/usr/bin/false\"\nadapter = \"claude-code\"\n\n[agents.worker_fake]\ncommand = \"{w}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
            l = lead_script.display(),
            w = worker_script.display(),
        ),
    )
    .unwrap();
    std::fs::write(
        repo.join("README.md"),
        include_str!("fixtures/project-guide.txt"),
    )
    .unwrap();
    run_process(
        Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q", "-b", "main"]),
    );
    run_process(Command::new("git").current_dir(&repo).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "add",
        "README.md",
        "octryx.toml",
        "src/lib.rs",
    ]));
    run_process(Command::new("git").current_dir(&repo).args([
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.com",
        "commit",
        "-qm",
        "fixture",
    ]));

    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        },
        workspace_octryx_binary(),
    )
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(PathBuf::from(env!("CARGO_BIN_EXE_octryx-sandbox"))));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let path_env = std::env::var("PATH").unwrap_or_default();
    let spawn_lead = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "lead_fake",
                "role": "lead",
                "workdir": repo,
                "session_id": "lead-net-os",
                "env": {
                    "PATH": path_env,
                    "HOME": home.display().to_string(),
                },
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
    wait_for(&repo.join("lead.tok"), &repo.join("lead-failed")).await;
    let lead_tok = fs::read_to_string(repo.join("lead.tok")).unwrap();

    let create_resp = rpc
        .call(
            METHOD_AGENT_TASK_CREATE,
            serde_json::json!({
                "token": lead_tok,
                "task": {
                    "id": "T-NET-OS",
                    "goal": "Bloquear rede apenas nos checks",
                    "acceptance": ["worker conecta e check é bloqueado"],
                    "allowed_paths": ["src/**"],
                    "checks": [format!("sh '{}'", check_script.display())],
                }
            }),
        )
        .await;
    assert!(create_resp.get("error").is_none(), "{create_resp:?}");

    let spawn_worker = rpc
        .call(
            METHOD_AGENT_SPAWN,
            serde_json::json!({
                "token": lead_tok,
                "profile": "worker_fake",
                "task_id": "T-NET-OS",
            }),
        )
        .await;
    assert!(spawn_worker.get("error").is_none(), "{spawn_worker:?}");
    let spawned: AgentSpawnResult = serde_json::from_value(spawn_worker["result"].clone()).unwrap();
    let wt = &spawned.worktree;
    wait_for(&wt.join("worker-net-ok"), &wt.join("worker-net-failed")).await;

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut passed = false;
    while Instant::now() < deadline {
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("tasks.T-NET-OS.>").unwrap(),
                Some(1),
                50,
            )
            .await
            .unwrap();
        if let Some(failed) = events
            .iter()
            .find(|e| e.event.event_type == "checks.failed")
        {
            panic!(
                "check violou checks_network=deny: {:?}",
                failed.event.payload
            );
        }
        if events.iter().any(|e| e.event.event_type == "checks.passed") {
            passed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(passed, "evento checks.passed não chegou");

    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": spawned.session_id, "grace_ms": 50 }),
        )
        .await;
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "lead-net-os", "grace_ms": 50 }),
        )
        .await;
    daemon.shutdown().await.unwrap();
    stop.store(true, Ordering::Release);
    let _ = accept_thread.join();
}

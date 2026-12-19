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

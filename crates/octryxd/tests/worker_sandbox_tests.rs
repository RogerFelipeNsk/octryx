use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::Command;
use std::time::Duration;

#[cfg(target_os = "macos")]
use std::path::PathBuf;
#[cfg(target_os = "macos")]
use std::time::Instant;

use octryx_core::SubjectFilter;
use octryx_core::api::{METHOD_SESSION_GET, METHOD_SESSION_KILL, METHOD_SESSION_SPAWN};
#[cfg(target_os = "macos")]
use octryxd::start_daemon_with_octryx_bin;
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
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

fn write_fake_config(workdir: &Path, script: &Path, mode: &str, env_allow: &str) {
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"{mode}\"\n\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = {env_allow}\n",
            script.display()
        ),
    ).unwrap();
}

async fn spawn_worker(
    rpc: &mut RpcClient,
    workdir: &Path,
    session_id: &str,
    env: BTreeMap<String, String>,
) -> Value {
    rpc.call(
        METHOD_SESSION_SPAWN,
        serde_json::json!({
            "profile": "fake", "role": "worker", "workdir": workdir,
            "session_id": session_id, "env": env, "cols": 80, "rows": 24,
        }),
    )
    .await
}

#[tokio::test]
async fn worker_sandbox_none_is_visible_in_session_and_spawned_event() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let workdir = root.path().join("work");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let script = workdir.join("fake.sh");
        write_exec(
            &script,
            "#!/bin/sh\nprintf ready > worker-ready\nsleep 30\n",
        );
        write_fake_config(&workdir, &script, "none", "[\"PATH\"]");

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let spawned = spawn_worker(&mut rpc, &workdir, "worker-none", BTreeMap::new()).await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");

        let info = rpc
            .call(
                METHOD_SESSION_GET,
                serde_json::json!({ "session_id": "worker-none" }),
            )
            .await;
        assert_eq!(info["result"]["sandbox"]["kind"], "none");
        assert!(
            info["result"]["sandbox"]["reason"]
                .as_str()
                .unwrap()
                .contains("worker_sandbox=none")
        );
        assert!(!data_dir.join("sandbox/worker-none.sb").exists());

        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("agents.worker-none.spawned").unwrap(),
                None,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        let event_payload = &events[0].event.payload;
        assert_eq!(event_payload["sandbox"]["kind"], "none");
        assert_eq!(event_payload["program"], script.display().to_string());

        let _ = rpc
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({
                    "session_id": "worker-none", "grace_ms": 50,
                }),
            )
            .await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("worker sandbox none test timed out");
}

#[tokio::test]
async fn lead_follows_lead_sandbox_setting_independently_of_worker_sandbox() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let workdir = root.path().join("work");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let script = workdir.join("fake-lead.sh");
        write_exec(&script, "#!/bin/sh\nsleep 30\n");
        fs::write(
            workdir.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\nlead_sandbox = \"none\"\n\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
                script.display()
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let spawned = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "fake", "role": "lead", "workdir": workdir,
                    "session_id": "lead-unsandboxed", "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");
        let info = rpc
            .call(
                METHOD_SESSION_GET,
                serde_json::json!({ "session_id": "lead-unsandboxed" }),
            )
            .await;
        assert_eq!(info["result"]["sandbox"]["kind"], "none");
        assert!(!data_dir.join("sandbox/lead-unsandboxed.sb").exists());
        let events = daemon
            .bus()
            .list(
                &SubjectFilter::parse("agents.lead-unsandboxed.spawned").unwrap(),
                None,
                10,
            )
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].event.payload["program"],
            script.display().to_string()
        );

        let _ = rpc
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": "lead-unsandboxed", "grace_ms": 50 }),
            )
            .await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("lead worker-sandbox test timed out");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn worker_runs_in_seatbelt_in_managed_worktree_and_keeps_mcp_hooks_and_git_working() {
    tokio::time::timeout(Duration::from_secs(35), async {
        let root = tempfile::Builder::new().prefix("octryx-worker-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let data_dir_tmp = tempfile::Builder::new().prefix("oxsb").tempdir_in("/tmp").unwrap();
        let data_dir = data_dir_tmp.path().to_path_buf();
        let worktrees = data_dir.join("worktrees");
        let workdir = worktrees.join("worker-real");
        let other_worktree = worktrees.join("other-worker");
        let tmpdir = root.path().join("fake-tmp");
        let repo = root.path().join("repo");
        for path in [&data_dir, &repo, &tmpdir] { fs::create_dir_all(path).unwrap(); }

        run_process(Command::new("git").current_dir(&repo).args(["init", "-q", "-b", "main"]));
        let script = repo.join("fake-worker.sh");
        let octryx = workspace_octryx_binary();
        write_exec(&script, &format!(r##"#!/bin/sh
set -e
echo changed > sandbox-change.txt
git add sandbox-change.txt
git -c user.name=Test -c user.email=test@example.com commit -qm worker-change
if echo escape > "$OCTRYX_DATA_DIR/worktrees/other-worker/escape" 2>/dev/null; then exit 42; fi
if echo escape > "$OCTRYX_DATA_DIR/octryx.db" 2>/dev/null; then exit 43; fi
if echo escape > "$OCTRYX_DATA_DIR/sandbox/worker-real.sb" 2>/dev/null; then exit 44; fi
printf '{{}}' | '{octryx}' --data-dir "$OCTRYX_DATA_DIR" hook pty-generic SandboxProbe
touch sandbox-hook-ok
cat <<'JSON' | '{octryx}' --data-dir "$OCTRYX_DATA_DIR" mcp > sandbox-mcp.jsonl
{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2024-11-05","capabilities":{{}},"clientInfo":{{"name":"fake-worker","version":"1"}}}}}}
{{"jsonrpc":"2.0","method":"notifications/initialized","params":{{}}}}
{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"status","arguments":{{}}}}}}
JSON
grep -q 'worker-real' sandbox-mcp.jsonl
touch sandbox-mcp-ok
sleep 30
"##, octryx = octryx.display()));
        write_fake_config(&repo, &script, "os", "[\"PATH\", \"HOME\", \"TMPDIR\"]");
        run_process(Command::new("git").current_dir(&repo).args([
            "-c", "user.name=Test", "-c", "user.email=test@example.com", "add", "octryx.toml", "fake-worker.sh",
        ]));
        run_process(Command::new("git").current_dir(&repo).args([
            "-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "-qm", "fixture",
        ]));
        run_process(Command::new("git").current_dir(&repo).args([
            "worktree", "add", "-q", "-b", "octryx/worker-real", workdir.to_str().unwrap(),
        ]));
        fs::create_dir_all(&other_worktree).unwrap();

        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig { data_dir: data_dir.clone(), rebuild_projections: false }, octryx,
        ).await.unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap_or_default());
        env.insert("TMPDIR".to_string(), tmpdir.display().to_string());
        let spawned = spawn_worker(&mut rpc, &workdir, "worker-real", env).await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");
        let profile = data_dir.join("sandbox/worker-real.sb");
        assert!(profile.is_file(), "perfil ausente durante a sessão");
        let profile_text = fs::read_to_string(&profile).unwrap();
        let canonical_data = data_dir.canonicalize().unwrap();
        let canonical_workdir = workdir.canonicalize().unwrap();
        let daemon_home = PathBuf::from(std::env::var("HOME").expect("HOME do processo de teste"))
            .canonicalize()
            .unwrap();
        let deny_rule = format!("(deny file-write* (subpath \"{}\"))", canonical_data.display());
        let allow_rule = format!("(allow file-write* (subpath \"{}\"))", canonical_workdir.display());
        let home_cache_allow = format!("(allow file-write* (subpath \"{}/.cache\"))", daemon_home.display());
        let deny_at = profile_text.find(&deny_rule).unwrap();
        let allow_at = deny_at + profile_text[deny_at..].find(&allow_rule).unwrap();
        assert!(deny_at < allow_at, "workdir não foi liberado depois do data_dir");
        assert!(profile_text.contains(&home_cache_allow), "HOME herdado não entrou no perfil: {home_cache_allow}");

        wait_for(&workdir.join("sandbox-hook-ok")).await;
        wait_for(&workdir.join("sandbox-mcp-ok")).await;
        assert!(workdir.join("sandbox-change.txt").is_file());
        // O commit do worker entrou na própria branch (os marcadores do teste ficam fora do commit).
        let last = run_process(Command::new("git").current_dir(&workdir).args(["log", "-1", "--format=%s", "octryx/worker-real"]));
        assert_eq!(String::from_utf8_lossy(&last.stdout).trim(), "worker-change");
        let tracked = run_process(Command::new("git").current_dir(&workdir).args(["ls-files", "--error-unmatch", "sandbox-change.txt"]));
        assert!(tracked.status.success(), "sandbox-change.txt não foi commitado");

        let info = rpc.call(METHOD_SESSION_GET, serde_json::json!({ "session_id": "worker-real" })).await;
        assert_eq!(info["result"]["sandbox"]["kind"], "macos-seatbelt");
        assert_eq!(info["result"]["workdir"], workdir.display().to_string());
        let _ = rpc.call(METHOD_SESSION_KILL, serde_json::json!({ "session_id": "worker-real", "grace_ms": 100 })).await;
        wait_absent(&profile).await;
        daemon.shutdown().await.unwrap();
    }).await.expect("worker Seatbelt integration timed out");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn reassigned_worker_commits_to_previous_head_branch_under_seatbelt() {
    tokio::time::timeout(Duration::from_secs(35), async {
        let root = tempfile::Builder::new()
            .prefix("octryx-worker-reassigned-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let data_dir_tmp = tempfile::Builder::new().prefix("oxsb").tempdir_in("/tmp").unwrap();
        let data_dir = data_dir_tmp.path().to_path_buf();
        let repo = root.path().join("repo");
        let worktrees = data_dir.join("worktrees");
        let workdir = worktrees.join("old-worker");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&worktrees).unwrap();
        fs::create_dir_all(&repo).unwrap();

        run_process(Command::new("git").current_dir(&repo).args(["init", "-q", "-b", "main"]));
        run_process(Command::new("git").current_dir(&repo).args(["config", "user.name", "Test"]));
        run_process(Command::new("git").current_dir(&repo).args([
            "config", "user.email", "test@example.com",
        ]));
        let script = repo.join("fake-reassigned-worker.sh");
        write_exec(
            &script,
            "#!/bin/sh\nset -e\nprintf reassigned > reassigned-commit.txt\ngit add reassigned-commit.txt\ngit commit -qm 'reassigned worker commit'\nprintf done > reassigned-commit-ok\nsleep 30\n",
        );
        write_fake_config(&repo, &script, "os", "[\"PATH\"]");
        run_process(Command::new("git").current_dir(&repo).args([
            "add", "fake-reassigned-worker.sh", "octryx.toml",
        ]));
        run_process(Command::new("git").current_dir(&repo).args(["commit", "-qm", "fixture"]));
        let previous_branch = "octryx/old-worker";
        run_process(Command::new("git").current_dir(&repo).args([
            "worktree", "add", "-q", "-b", previous_branch, workdir.to_str().unwrap(),
        ]));

        let octryx = workspace_octryx_binary();
        let daemon = start_daemon_with_octryx_bin(
            DaemonConfig {
                data_dir: data_dir.clone(),
                rebuild_projections: false,
            },
            octryx,
        )
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let mut env = BTreeMap::new();
        env.insert("PATH".to_string(), std::env::var("PATH").unwrap_or_default());
        let spawned = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "fake", "role": "worker", "workdir": workdir,
                    "session_id": "worker-new", "env": env, "cols": 80, "rows": 24,
                    "managed_worktree": true,
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");

        let profile = data_dir.join("sandbox/worker-new.sb");
        assert!(profile.is_file(), "perfil ausente durante a sessão reatribuída");
        let profile_text = fs::read_to_string(&profile).unwrap();
        let canonical_common = repo.join(".git").canonicalize().unwrap();
        let old_branch_rule = format!(
            "(allow file-write* (literal \"{}/refs/heads/{}\"))",
            canonical_common.display(),
            previous_branch
        );
        assert!(
            profile_text.contains(&old_branch_rule),
            "perfil não liberou branch do HEAD anterior: {old_branch_rule}"
        );
        assert!(!profile_text.contains("refs/heads/octryx/worker-new"));

        wait_for(&workdir.join("reassigned-commit-ok")).await;
        let branch = run_process(
            Command::new("git")
                .current_dir(&workdir)
                .args(["branch", "--show-current"]),
        );
        assert_eq!(String::from_utf8_lossy(&branch.stdout).trim(), previous_branch);
        let log = run_process(
            Command::new("git")
                .current_dir(&workdir)
                .args(["log", "-1", "--format=%s"]),
        );
        assert_eq!(String::from_utf8_lossy(&log.stdout).trim(), "reassigned worker commit");

        let _ = rpc
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": "worker-new", "grace_ms": 100 }),
            )
            .await;
        wait_absent(&profile).await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("reassigned worker Seatbelt test timed out");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn worker_sandbox_os_rejects_injected_missing_sandbox_exec() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let workdir = root.path().join("work");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&workdir).unwrap();
    let script = workdir.join("fake.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");
    write_fake_config(&workdir, &script, "os", "[\"PATH\"]");
    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.clone(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(root.path().join("example-missing-sandbox-exec")));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let result = spawn_worker(&mut rpc, &workdir, "worker-os-missing", BTreeMap::new()).await;
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("sandbox-exec executável")
    );
    assert!(!data_dir.join("sandbox/worker-os-missing.sb").exists());
    daemon.shutdown().await.unwrap();
}

#[cfg(target_os = "macos")]
fn workspace_octryx_binary() -> PathBuf {
    // O `octryx` (crate octryx-cli) fica ao lado do `octryxd` no diretório de saída do cargo.
    let octryx = Path::new(env!("CARGO_BIN_EXE_octryxd")).with_file_name("octryx");
    assert!(
        octryx.is_file(),
        "binário octryx ausente em {}; rode a suíte do workspace (cargo test --workspace)",
        octryx.display()
    );
    octryx
}

#[cfg(target_os = "macos")]
fn run_process(command: &mut Command) -> std::process::Output {
    use std::process::Stdio;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            let output = child.wait_with_output().unwrap();
            assert!(
                status.success(),
                "processo de fixture falhou: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return output;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("processo de fixture excedeu timeout");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
async fn wait_for(path: &Path) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timeout aguardando {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[cfg(target_os = "macos")]
async fn wait_absent(path: &Path) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timeout aguardando remoção de {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Codex e agy aplicam o próprio seatbelt, que não aninha no do Octryx: no sandbox de SO o
/// daemon precisa entregar os argumentos já ajustados pelo adapter (`-s danger-full-access` e
/// `enableTerminalSandbox: false`). Prova pelo evento `spawned`, com programas falsos.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn os_sandbox_turns_off_the_harness_own_sandbox_for_codex_and_agy_workers() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let root = tempfile::Builder::new()
            .prefix("oxsa")
            .tempdir_in("/tmp")
            .unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let data_dir = root_path.join("d");
        let workdir = root_path.join("w");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        run_process(Command::new("git").current_dir(&workdir).args(["init", "-q", "-b", "main"]));
        let script = root_path.join("fake-harness.sh");
        write_exec(&script, "#!/bin/sh\nsleep 30\n");
        fs::write(
            workdir.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"os\"\n\n\
                 [agents.codex]\ncommand = \"{s}\"\nadapter = \"codex\"\nenv_allow = [\"PATH\", \"HOME\"]\n\n\
                 [agents.agy]\ncommand = \"{s}\"\nadapter = \"antigravity\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
                s = script.display()
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.clone(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let env: BTreeMap<String, String> = [("HOME", root_path.join("home"))]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.display().to_string()))
            .collect();
        for (profile, sid) in [("codex", "w-codex"), ("agy", "w-agy")] {
            let spawned = rpc
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": profile, "role": "worker", "workdir": workdir,
                        "session_id": sid, "env": env, "cols": 80, "rows": 24,
                    }),
                )
                .await;
            assert!(spawned.get("error").is_none(), "{profile}: {spawned:?}");
            let events = daemon
                .bus()
                .list(
                    &SubjectFilter::parse(&format!("agents.{sid}.spawned")).unwrap(),
                    None,
                    10,
                )
                .await
                .unwrap();
            let payload = &events[0].event.payload;
            assert_eq!(payload["sandbox"]["kind"], "macos-seatbelt", "{profile}");
            let args: Vec<String> = payload["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap().to_string())
                .collect();
            if profile == "codex" {
                let pos = args.iter().position(|a| a == "-s").expect("codex sem -s");
                assert_eq!(args[pos + 1], "danger-full-access", "{args:?}");
                assert!(!args.iter().any(|a| a == "workspace-write"), "{args:?}");
                assert!(!args.iter().any(|a| a.starts_with("sandbox_workspace_write.")), "{args:?}");
                assert!(args.windows(2).any(|a| a == ["--ask-for-approval", "never"]), "{args:?}");
            } else {
                let pos = args.iter().position(|a| a == "--settings").expect("agy sem --settings");
                let settings: Value = serde_json::from_str(&args[pos + 1]).unwrap();
                assert_eq!(settings["enableTerminalSandbox"], Value::Bool(false), "{settings}");
            }
            let _ = rpc
                .call(
                    METHOD_SESSION_KILL,
                    serde_json::json!({ "session_id": sid, "grace_ms": 50 }),
                )
                .await;
        }
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("harness own sandbox test timed out");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn daemon_worker_and_check_enforce_deny_read_and_allow_read() {
    use octryx_adapters::all_harness_credential_paths;
    use octryx_core::api::{AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE};

    tokio::time::timeout(Duration::from_secs(35), async {
        let root = tempfile::Builder::new()
            .prefix("oxdr")
            .tempdir_in("/tmp")
            .unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let data_dir = root_path.join("d");
        let repo = root_path.join("r");
        let home = root_path.join("h");
        let tmpdir = root_path.join("t");
        for path in [&data_dir, &repo, &home, &tmpdir, &repo.join("src")] {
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
        write_exec(
            &lead_script,
            "#!/bin/sh\nprintf '%s' \"$OCTRYX_SESSION_TOKEN\" > lead.tok\nsleep 30\n",
        );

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
            "git -c user.name=Test -c user.email=test@example.com commit -qm 'deny-read ok' || fail 'git commit'\n",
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
                 [agents.lead_fake]\ncommand = \"{l}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\"]\n\n\
                 [roles.reviewer]\nprofile = \"reviewer_fake\"\n\n[agents.reviewer_fake]\ncommand = \"/usr/bin/false\"\nadapter = \"claude-code\"\n\n[agents.claude_fake]\ncommand = \"{w}\"\nadapter = \"claude-code\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\"]\n",
                l = lead_script.display(),
                w = worker_script.display(),
            ),
        )
        .unwrap();
        std::fs::write(repo.join("README.md"), include_str!("fixtures/project-guide.txt")).unwrap();
        run_process(Command::new("git").current_dir(&repo).args(["init", "-q", "-b", "main"]));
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
                        "TMPDIR": tmpdir.display().to_string(),
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
        wait_for(&repo.join("lead.tok")).await;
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
        let spawned: AgentSpawnResult =
            serde_json::from_value(spawn_worker["result"].clone()).unwrap();
        let wt = &spawned.worktree;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !wt.join("worker-read-ok").exists() {
            if let Ok(reason) = fs::read_to_string(wt.join("worker-read-failed")) {
                panic!("worker violou deny_read: {reason}");
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timeout aguardando worker-read-ok"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // O hook post-commit do worktree já entrega a task; aqui basta esperar os checks.
        let checks_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut passed = false;
        while tokio::time::Instant::now() < checks_deadline {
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
            if events
                .iter()
                .any(|e| e.event.event_type == "checks.passed")
            {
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
                serde_json::json!({ "session_id": "lead-deny", "grace_ms": 50 }),
            )
            .await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("daemon deny_read test timed out");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn daemon_checks_network_deny_refuses_check_when_worker_sandbox_none() {
    use octryx_core::api::{AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE};

    tokio::time::timeout(Duration::from_secs(30), async {
        let root = tempfile::Builder::new()
            .prefix("oxcn")
            .tempdir_in("/tmp")
            .unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let data_dir = root_path.join("d");
        let repo = root_path.join("r");
        let home = root_path.join("h");
        let tmpdir = root_path.join("t");
        for path in [&data_dir, &repo, &home, &tmpdir, &repo.join("src")] {
            fs::create_dir_all(path).unwrap();
        }
        let marker = root_path.join("check-ran");
        let lead_script = root_path.join("fake-lead.sh");
        write_exec(
            &lead_script,
            "#!/bin/sh\nprintf '%s' \"$OCTRYX_SESSION_TOKEN\" > lead.tok\nsleep 30\n",
        );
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
                 [agents.lead_fake]\ncommand = \"{l}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\"]\n\n\
                 [roles.reviewer]\nprofile = \"reviewer_fake\"\n\n[agents.reviewer_fake]\ncommand = \"/usr/bin/false\"\nadapter = \"claude-code\"\n\n[agents.worker_fake]\ncommand = \"{w}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\"]\n",
                l = lead_script.display(),
                w = worker_script.display(),
            ),
        )
        .unwrap();
        std::fs::write(repo.join("README.md"), include_str!("fixtures/project-guide.txt")).unwrap();
        run_process(Command::new("git").current_dir(&repo).args(["init", "-q", "-b", "main"]));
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
                        "TMPDIR": tmpdir.display().to_string(),
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
        wait_for(&repo.join("lead.tok")).await;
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
        let spawned: AgentSpawnResult =
            serde_json::from_value(spawn_worker["result"].clone()).unwrap();
        wait_for(&spawned.worktree.join("worker-ok")).await;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut escalated_payload = None;
        while tokio::time::Instant::now() < deadline {
            let events = daemon
                .bus()
                .list(
                    &SubjectFilter::parse("tasks.T-NET-NONE.>").unwrap(),
                    Some(1),
                    50,
                )
                .await
                .unwrap();
            if events
                .iter()
                .any(|e| e.event.event_type == "checks.passed")
            {
                panic!("check não deveria ter passado com worker_sandbox=none e checks_network=deny");
            }
            if events
                .iter()
                .any(|e| e.event.event_type == "checks.failed")
            {
                panic!("erro do executor não deveria virar checks.failed");
            }
            if let Some(escalated) = events
                .iter()
                .find(|e| e.event.event_type == "escalated")
            {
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
    })
    .await
    .expect("daemon checks_network none test timed out");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn daemon_checks_network_deny_blocks_tcp_without_affecting_worker() {
    use octryx_core::api::{AgentSpawnResult, METHOD_AGENT_SPAWN, METHOD_AGENT_TASK_CREATE};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    tokio::time::timeout(Duration::from_secs(35), async {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !stop_thread.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                if let Ok((stream, _)) = listener.accept() {
                    drop(stream);
                } else {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        });

        let root = tempfile::Builder::new()
            .prefix("oxcm")
            .tempdir_in("/tmp")
            .unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let data_dir = root_path.join("d");
        let repo = root_path.join("r");
        let home = root_path.join("h");
        let tmpdir = root_path.join("t");
        for path in [&data_dir, &repo, &home, &tmpdir, &repo.join("src")] {
            fs::create_dir_all(path).unwrap();
        }
        let lead_script = root_path.join("fake-lead.sh");
        write_exec(
            &lead_script,
            "#!/bin/sh\nprintf '%s' \"$OCTRYX_SESSION_TOKEN\" > lead.tok\nsleep 30\n",
        );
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
                 [agents.lead_fake]\ncommand = \"{l}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\"]\n\n\
                 [roles.reviewer]\nprofile = \"reviewer_fake\"\n\n[agents.reviewer_fake]\ncommand = \"/usr/bin/false\"\nadapter = \"claude-code\"\n\n[agents.worker_fake]\ncommand = \"{w}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\"]\n",
                l = lead_script.display(),
                w = worker_script.display(),
            ),
        )
        .unwrap();
        std::fs::write(repo.join("README.md"), include_str!("fixtures/project-guide.txt")).unwrap();
        run_process(Command::new("git").current_dir(&repo).args(["init", "-q", "-b", "main"]));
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
                        "TMPDIR": tmpdir.display().to_string(),
                    },
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawn_lead.get("error").is_none(), "{spawn_lead:?}");
        wait_for(&repo.join("lead.tok")).await;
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
        let spawned: AgentSpawnResult =
            serde_json::from_value(spawn_worker["result"].clone()).unwrap();
        let wt = &spawned.worktree;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !wt.join("worker-net-ok").exists() {
            if let Ok(reason) = fs::read_to_string(wt.join("worker-net-failed")) {
                panic!("checks_network=deny bloqueou o worker: {reason}");
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timeout aguardando worker-net-ok"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let checks_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut passed = false;
        while tokio::time::Instant::now() < checks_deadline {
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
                panic!("check violou checks_network=deny: {:?}", failed.event.payload);
            }
            if events
                .iter()
                .any(|e| e.event.event_type == "checks.passed")
            {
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
    })
    .await
    .expect("daemon checks_network os test timed out");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn strict_worker_pty_uses_private_cache_and_proxy_without_reading_sibling() {
    #[cfg(target_os = "linux")]
    if !octryxd::landlock::landlock_supports_tcp() {
        // Sem ABI 4 o launcher recusa a execução. O teste de sucesso exige controle TCP.
        return;
    }
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let workdir = root.path().join("work");
    let home = root.path().join("fixture-home");
    for path in [&workdir, &home, &data_dir] {
        fs::create_dir(path).unwrap();
    }
    fs::write(home.join("private-fixture"), "synthetic").unwrap();
    fs::write(workdir.join("input"), "fixture\n").unwrap();
    let script = workdir.join("fake.sh");
    write_exec(
        &script,
        r#"#!/bin/sh
fail() { printf '%s' "$1" > verdict; exit 1; }
[ -t 0 ] || fail pty
read -r input < input && [ "$input" = fixture ] || fail workdir
case "$TMPDIR" in */octryx-cache-*/tmp) ;; *) fail tmpdir ;; esac
printf 'example\n' > "$TMPDIR/probe" || fail tmp-write
read -r probe < "$TMPDIR/probe" && [ "$probe" = example ] || fail tmp-read
/bin/cat input >/dev/null || fail reader
if /bin/cat ../fixture-home/private-fixture >/dev/null 2>&1; then fail secret; fi
case "$HTTPS_PROXY" in http://octryx:?*@127.0.0.1:[0-9]*) ;; *) fail proxy ;; esac
[ "$HTTP_PROXY" = "$HTTPS_PROXY" ] && [ "$https_proxy" = "$HTTP_PROXY" ] || fail proxy-env
printf '%s' "$TMPDIR" > cache-location
printf ok > verdict
"#,
    );
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            r#"
[notify]
command = []
[policy]
sandbox_profile = "strict"
worker_sandbox = "os"
lead_sandbox = "os"
[sandbox.strict]
read = []
write = []
domains = ["example.invalid"]
[agents.fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["HOME", "PATH"]
"#,
            script.display()
        ),
    )
    .unwrap();

    let daemon = start_daemon(DaemonConfig {
        data_dir,
        rebuild_projections: false,
    })
    .await
    .unwrap();
    #[cfg(target_os = "linux")]
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(env!("CARGO_BIN_EXE_octryx-sandbox").into()));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let spawned = spawn_worker(
        &mut rpc,
        &workdir,
        "worker-strict",
        BTreeMap::from([("HOME".to_owned(), home.display().to_string())]),
    )
    .await;
    assert!(
        spawned.get("error").is_none(),
        "falha ao iniciar worker strict"
    );
    let verdict = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(result) = fs::read_to_string(workdir.join("verdict"))
                && !result.is_empty()
            {
                break result;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("worker strict não produziu veredito");
    assert_eq!(verdict, "ok");
    let tmp = fs::read_to_string(workdir.join("cache-location")).unwrap();
    daemon.shutdown().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while Path::new(&tmp).exists() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("cache do worker permaneceu após o encerramento");
}

//! Kiro pelo daemon com um `kiro-cli` falso: o script lê o agente da sessão gerado pelo
//! adapter (`.kiro/agents/octryx-<sessão>.json`), roda os comandos de hook dele com os
//! payloads medidos no Kiro 3.8.2 e grava os códigos de saída.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

fn workspace_octryx_binary() -> PathBuf {
    let octryx = Path::new(env!("CARGO_BIN_EXE_octryxd")).with_file_name("octryx");
    assert!(
        octryx.is_file(),
        "binário octryx ausente em {}; rode a suíte do workspace (cargo test --workspace)",
        octryx.display()
    );
    octryx
}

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

/// Script falso: acha o agente pelo `--agent <nome>`, extrai o comando de cada gatilho e
/// roda com o payload do Kiro no stdin, gravando o código de saída em `<gatilho>.rc`.
const FAKE_KIRO: &str = r#"#!/bin/sh
echo "$TMPDIR" > worker-tmp
name=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--agent" ]; then name="$2"; fi
  shift
done
agent=".kiro/agents/$name.json"
[ -f "$agent" ] || { echo "sem agente $agent" > fake-error; sleep 30; exit 1; }
hook() {
  trigger="$1"; payload="$2"
  cmd=$(grep -o "\"command\": \"[^\"]*hook [^\"]*kiro $trigger\"" "$agent" | sed 's/^"command": "//; s/"$//')
  [ -n "$cmd" ] || { echo "sem hook $trigger" > fake-error; return; }
  printf '%s' "$payload" | sh -c "$cmd" > "$trigger.out" 2> "$trigger.err"
  echo $? > "$trigger.rc"
}
sid='"session_id":"sess_11111111-2222-3333-4444-555555555555"'
hook agentSpawn "{$sid,\"hook_event_name\":\"AgentSpawn\",\"cwd\":\"$PWD\"}"
hook userPromptSubmit "{$sid,\"hook_event_name\":\"UserPromptSubmit\",\"cwd\":\"$PWD\",\"prompt\":\"oi\"}"
touch busy-sent
while [ ! -f go-on ]; do sleep 0.05; done
hook preToolUse "{$sid,\"hook_event_name\":\"PreToolUse\",\"cwd\":\"$PWD\",\"tool_use_id\":\"t1\",\"tool_name\":\"execute_bash\",\"tool_input\":{\"command\":\"git push origin main\",\"description\":\"push\"}}"
mv preToolUse.rc deny.rc; mv preToolUse.err deny.err
hook preToolUse "{$sid,\"hook_event_name\":\"PreToolUse\",\"cwd\":\"$PWD\",\"tool_use_id\":\"t2\",\"tool_name\":\"execute_bash\",\"tool_input\":{\"command\":\"echo hi\",\"description\":\"echo\"}}"
mv preToolUse.rc allow.rc
hook postToolUse '{}'
hook stop "{$sid,\"hook_event_name\":\"Stop\",\"cwd\":\"$PWD\"}"
touch fake-done
sleep 30
"#;

async fn session_state(rpc: &mut RpcClient, sid: &str) -> Value {
    let got = rpc
        .call(METHOD_SESSION_GET, serde_json::json!({ "session_id": sid }))
        .await;
    got["result"].clone()
}

#[tokio::test]
async fn kiro_worker_hooks_drive_state_and_policy_denies_with_exit_2() {
    tokio::time::timeout(Duration::from_secs(40), async {
        let root = tempfile::Builder::new()
            .prefix("oxk")
            .tempdir_in("/tmp")
            .unwrap();
        let root_path = root.path().canonicalize().unwrap();
        let data_dir = root_path.join("d");
        let workdir = root_path.join("w");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&workdir).unwrap();
        let git = std::process::Command::new("git")
            .current_dir(&workdir)
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap();
        assert!(git.success());
        let script = root_path.join("kiro-cli");
        fs::write(&script, FAKE_KIRO).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            workdir.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\nworker_sandbox = \"none\"\n\n\
                 [agents.kiro]\ncommand = \"{}\"\nadapter = \"kiro\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
                script.display()
            ),
        )
        .unwrap();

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
        let sid = "k-worker";
        let spawned = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "kiro", "role": "worker", "workdir": workdir,
                    "session_id": sid, "cols": 80, "rows": 24,
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");

        wait_for(&workdir.join("busy-sent")).await;
        assert!(!workdir.join("fake-error").exists(), "{:?}", fs::read_to_string(workdir.join("fake-error")));
        let tmp = PathBuf::from(fs::read_to_string(workdir.join("worker-tmp")).unwrap().trim());
        assert!(tmp.file_name().unwrap().to_str().unwrap().starts_with("octryx-worker-"));
        assert_eq!(fs::metadata(&tmp).unwrap().permissions().mode() & 0o777, 0o700);
        let sentinel = workdir.join("sentinel");
        fs::write(&sentinel,"keep").unwrap();
        std::os::unix::fs::symlink(&sentinel,tmp.join("link")).unwrap();
        let busy = session_state(&mut rpc, sid).await;
        assert_eq!(busy["state"]["state"], "busy", "{busy}");
        assert_eq!(
            busy["native_session_id"], "sess_11111111-2222-3333-4444-555555555555",
            "{busy}"
        );

        fs::write(workdir.join("go-on"), "").unwrap();
        wait_for(&workdir.join("fake-done")).await;
        assert!(!workdir.join("fake-error").exists(), "{:?}", fs::read_to_string(workdir.join("fake-error")));
        assert_eq!(fs::read_to_string(workdir.join("deny.rc")).unwrap().trim(), "2");
        assert!(
            !fs::read_to_string(workdir.join("deny.err")).unwrap().trim().is_empty(),
            "deny sem motivo no stderr"
        );
        assert_eq!(fs::read_to_string(workdir.join("allow.rc")).unwrap().trim(), "0");
        let idle = session_state(&mut rpc, sid).await;
        assert_eq!(idle["state"]["state"], "idle", "{idle}");

        let report = rpc.call("doctor.permissions",serde_json::json!({})).await;
        let signals = &report["result"]["signals"];
        assert_eq!(signals["git_policy"].as_u64().or_else(||signals["policy_deny"].as_u64()),Some(1),"{report}");
        assert!(!report.to_string().contains("origin main"));
        let _ = rpc
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": sid, "grace_ms": 50 }),
            )
            .await;
        daemon.shutdown().await.unwrap();
        assert!(!tmp.exists());
        assert_eq!(fs::read_to_string(sentinel).unwrap(),"keep");
    })
    .await
    .expect("kiro daemon test timed out");
}

#[tokio::test]
async fn codex_fake_executes_generated_pretool_hook_and_policy_blocks_push() {
    tokio::time::timeout(Duration::from_secs(35), async {
        let root = tempfile::Builder::new().prefix("oxc").tempdir_in("/tmp").unwrap();
        let root = root.path().canonicalize().unwrap();
        let data = root.join("d");
        let work = root.join("w");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&work).unwrap();
        let git = std::process::Command::new("git")
            .current_dir(&work)
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap();
        assert!(git.success());
        let octryx = workspace_octryx_binary();
        let script = root.join("codex");
        let fake = r##"#!/bin/sh
for arg in "$@"; do case "$arg" in hooks.PreToolUse=*) hook_cfg="${arg#*=}";; esac; done
echo "$hook_cfg" > "$PWD/generated-hook"
hook_cmd=$(printf '%s' "$hook_cfg" | sed -E 's/.*command="([^"]+)".*/\1/')
printf '{"session_id":"019f-fake","transcript_path":null,"cwd":"%s","hook_event_name":"PreToolUse","model":"gpt-6-luna","tool_name":"Bash","tool_input":{"command":"git push origin main"},"tool_use_id":"call_1"}' "$PWD" | sh -c "$hook_cmd" 2> "$PWD/deny.err"
echo $? > "$PWD/deny.rc"
printf '{"session_id":"019f-fake","transcript_path":null,"cwd":"%s","hook_event_name":"PreToolUse","model":"gpt-6-luna","tool_name":"Bash","tool_input":{"command":"git status --short"},"tool_use_id":"call_2"}' "$PWD" | sh -c "$hook_cmd" 2> "$PWD/allow.err"
echo $? > "$PWD/allow.rc"
sleep 30
"##.to_string();
        fs::write(&script, fake).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(work.join("octryx.toml"), format!("[notify]\ncommand = []\n\n[policy]\ndeny_patterns = [\"^git push origin main$\"]\nworker_sandbox = \"none\"\n\n[agents.codex]\ncommand = \"{}\"\nadapter = \"codex\"\nenv_allow = [\"PATH\", \"HOME\"]\n", script.display())).unwrap();
        let daemon = start_daemon_with_octryx_bin(DaemonConfig { data_dir: data, rebuild_projections: false }, octryx).await.unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let spawned = rpc.call(METHOD_SESSION_SPAWN, serde_json::json!({"profile":"codex","role":"worker","workdir":work,"session_id":"codex-fake","cols":80,"rows":24})).await;
        assert!(spawned.get("error").is_none(), "{spawned:?}");
        wait_for(&work.join("allow.rc")).await;
        assert!(fs::read_to_string(work.join("generated-hook")).unwrap().contains("hook --deadline-secs 310 codex PreToolUse"));
        assert_eq!(fs::read_to_string(work.join("deny.rc")).unwrap().trim(), "2");
        assert!(fs::read_to_string(work.join("deny.err")).unwrap().contains("bloqueado pela política"));
        assert_eq!(fs::read_to_string(work.join("allow.rc")).unwrap().trim(), "0");
        let _ = rpc.call(METHOD_SESSION_KILL, serde_json::json!({"session_id":"codex-fake","grace_ms":50})).await;
        daemon.shutdown().await.unwrap();
    }).await.expect("codex fake daemon test timed out");
}

#[tokio::test]
async fn two_kiro_ptys_pending_approval_does_not_block_peer_or_imply_idle() {
    use serde_json::json;
    let root = tempfile::Builder::new()
        .prefix("ox2")
        .tempdir_in("/tmp")
        .unwrap();
    let path = root.path().canonicalize().unwrap();
    let daemon = start_daemon_with_octryx_bin(
        DaemonConfig {
            data_dir: path.join("data"),
            rebuild_projections: false,
        },
        workspace_octryx_binary(),
    )
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    // Mesmo corpo de turno nos dois controles. Sem daemon, apenas o transporte
    // de hook é substituído por uma barreira local sem política real.
    let child = |name: &str| {
        let fake = FAKE_KIRO.replace("touch busy-sent", "echo working; touch busy-sent");
        if name == "slow" {
            fake.replace("git push origin main", "git branch -D old")
        } else {
            fake
        }
    };
    let mut direct = Vec::new();
    for name in ["slow", "fast"] {
        let dir = path.join(format!("control-{name}"));
        fs::create_dir(&dir).unwrap();
        let script = child(name);
        let body = &script[script.find("sid='").unwrap()..];
        let shim = r#"hook() {
  if [ "$1" = preToolUse ] && [ -f slow ] && [ ! -f deny.rc ]; then
    touch pending
    while [ ! -f release ]; do sleep 0.05; done
  fi
  touch "$1.err"
  if [ "$1" = preToolUse ] && [ ! -f deny.rc ]; then echo 2 > "$1.rc"; else echo 0 > "$1.rc"; fi
}
"#;
        if name == "slow" {
            fs::write(dir.join("slow"), "").unwrap();
        }
        direct.push(
            octryx_pty::PtySession::spawn(octryx_pty::SpawnSpec {
                program: "/bin/sh".into(),
                args: vec![
                    "-c".into(),
                    format!("{shim}{}", body.replace("sleep 30", "exit 0")),
                ],
                cwd: dir.clone(),
                env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                cols: 80,
                rows: 24,
                raw_log: None,
                ring_capacity: 8192,
            })
            .unwrap(),
        );
        wait_for(&dir.join("busy-sent")).await;
    }
    fs::write(path.join("control-slow/go-on"), "").unwrap();
    wait_for(&path.join("control-slow/pending")).await;
    let direct_start = std::time::Instant::now();
    fs::write(path.join("control-fast/go-on"), "").unwrap();
    wait_for(&path.join("control-fast/fake-done")).await;
    let direct_ms = direct_start.elapsed().as_millis();
    assert!(!path.join("control-slow/fake-done").exists());
    fs::write(path.join("control-slow/release"), "").unwrap();
    for pty in direct {
        assert_eq!(pty.wait(), Some(0));
    }
    for name in ["slow", "fast"] {
        let dir = path.join(name);
        fs::create_dir(&dir).unwrap();
        assert!(
            std::process::Command::new("git")
                .current_dir(&dir)
                .args(["init", "-q", "-b", "main"])
                .status()
                .unwrap()
                .success()
        );
        let script = dir.join("kiro-cli");
        fs::write(&script, child(name)).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("octryx.toml"),format!("[notify]\ncommand=[]\n[agents.kiro]\ncommand=\"{}\"\nadapter=\"kiro\"\nenv_allow=[\"PATH\",\"HOME\"]\n",script.display())).unwrap();
        let result=rpc.call(METHOD_SESSION_SPAWN,json!({"profile":"kiro","session_id":name,"cols":80,"rows":24,"role":"worker","workdir":dir,"env":{"HOME":path,"PATH":std::env::var("PATH").unwrap()}})).await;
        assert!(result["error"].is_null(), "{result}");
        wait_for(&dir.join("busy-sent")).await;
    }
    // Pausa apenas o relógio do executor, sem aguardar os intervalos reais do cliente.
    tokio::time::pause();
    for seconds in [306, 927, 306] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::task::yield_now().await;
    }
    tokio::time::resume();
    fs::write(path.join("slow/go-on"), "").unwrap();
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let res = rpc.call("approval.list", json!({})).await;
            if res["result"]["pending"]
                .as_array()
                .is_some_and(|v| v.len() == 1)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        rpc.call("system.stop_idle", json!({})).await["result"]["stopping"],
        false
    );
    let silent = session_state(&mut rpc, "fast").await;
    let managed_start = std::time::Instant::now();
    fs::write(path.join("fast/go-on"), "").unwrap();
    wait_for(&path.join("fast/fake-done")).await;
    eprintln!(
        "direct_ms={direct_ms} managed_ms={}",
        managed_start.elapsed().as_millis()
    );
    assert!(!path.join("slow/fake-done").exists());
    assert_eq!(
        fs::read_to_string(path.join("fast/allow.rc"))
            .unwrap()
            .trim(),
        "0"
    );
    let metrics = rpc
        .call("session.metrics", json!({"session_id":"fast"}))
        .await;
    let trace = &metrics["result"]["timing"];
    let marks = trace["marks"].as_array().unwrap();
    assert!(marks.iter().any(|m| m[2] == "post_tool"));
    let decision = marks.iter().find(|m| m[2] == "allow").unwrap();
    let stages: Vec<_> = marks
        .iter()
        .filter(|m| m[1] == decision[1])
        .map(|m| m[2].as_str().unwrap())
        .collect();
    assert_eq!(
        stages,
        [
            "hook_enter",
            "pre_tool",
            "supervisor_reply",
            "allow",
            "hook_exit",
            "rpc_ready",
            "response_sent"
        ]
    );
    assert!(trace["last_pty_ms"].is_number());
    let stamps: Vec<u64> = marks
        .iter()
        .filter(|m| m[1] == decision[1])
        .map(|m| m[0].as_u64().unwrap())
        .collect();
    assert!(stamps.is_sorted());
    eprintln!(
        "hook_ms={} decision_ms={} write_ms={}",
        stamps[6] - stamps[0],
        stamps[3] - stamps[0],
        stamps[6] - stamps[5]
    );
    for private in ["origin", "echo hi", "sess_", "session_id", "worker-tmp"] {
        assert!(!trace.to_string().contains(private));
    }
    tokio::time::timeout(Duration::from_secs(8), daemon.shutdown())
        .await
        .expect("hook pendente prendeu shutdown")
        .unwrap();
    assert_eq!(silent["state"]["state"], "busy");
}

#[test]
fn two_direct_ptys_fragmented_permission_detach_and_independent_progress() {
    use octryx_pty::{PtySession, SpawnSpec};
    let dir = tempfile::tempdir().unwrap();
    let spawn = || {
        PtySession::spawn(SpawnSpec {
        program:"/bin/sh".into(),args:vec!["-c".into(),r#"read start
printf '\033]7501;state=bloc'
sleep 0.05
printf 'ked:kind=permission\007'
read answer
if test "$answer" = yes; then printf '\033]7501;state=working\007'; else printf '\033]7501;state=idle\007'; fi
exit 0"#.into()],
        cwd:dir.path().to_owned(),env:vec![("PATH".into(),"/usr/bin:/bin".into())],
        cols:80,rows:24,raw_log:None,ring_capacity:8192,
    }).unwrap()
    };
    let a = spawn();
    let b = spawn();
    let timeout = Duration::from_secs(5);
    let ar = a.subscribe_osc();
    let br = b.subscribe_osc();
    for (pty, rx) in [(&a, &ar), (&b, &br)] {
        let terminal = pty.attach((80, 24)).unwrap();
        terminal.write(b"start\n").unwrap();
        let signal = rx.recv_timeout(timeout).unwrap();
        assert_eq!(signal.code, 7501);
        assert_eq!(signal.data, "state=blocked:kind=permission");
        terminal.detach();
        assert_eq!(pty.try_wait().unwrap(), None);
    }
    b.write(b"no\n").unwrap();
    assert_eq!(br.recv_timeout(timeout).unwrap().data, "state=idle");
    assert_eq!(b.wait(), Some(0));
    assert_eq!(a.try_wait().unwrap(), None);
    a.write(b"yes\n").unwrap();
    assert_eq!(ar.recv_timeout(timeout).unwrap().data, "state=working");
    assert_eq!(a.wait(), Some(0));
}

#[tokio::test]
async fn idle_shutdown_acknowledges_and_closes_socket() {
    let tmp = tempfile::tempdir().unwrap();
    use serde_json::json;
    let daemon = octryxd::start_daemon(DaemonConfig {
        data_dir: tmp.path().to_owned(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let socket = daemon.socket_path().to_owned();
    let mut rpc = RpcClient::connect(&socket).await;
    assert_eq!(
        rpc.call("system.stop_idle", json!({})).await["result"]["stopping"],
        true
    );
    tokio::time::timeout(Duration::from_secs(5), daemon.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!socket.exists());
}

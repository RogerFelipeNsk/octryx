//! D52: ação humana exige chamador vivo e fora de qualquer sandbox de agente.
//!
//! O daemon sobe em pasta temporária com uma sonda injetada no lugar da marca real do kernel.
//! Os clientes rodam no próprio processo de teste, então a sonda decide quem é "confinado".

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use octryx_core::api::{ERR_FORBIDDEN, METHOD_AGENT_WHOAMI, METHOD_HOOK_REPORT};
use octryxd::security::ConfinementProbe;
use octryxd::{DaemonConfig, DaemonHandle, start_daemon_with_probe_for_test};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Sonda de teste: o daemon e o chamador têm a marca que o teste mandar.
struct FakeProbe {
    daemon: bool,
    caller: AtomicBool,
}

impl FakeProbe {
    fn new(daemon: bool, caller: bool) -> Arc<Self> {
        Arc::new(Self {
            daemon,
            caller: AtomicBool::new(caller),
        })
    }
}

impl ConfinementProbe for FakeProbe {
    fn is_confined(&self, _pid: u32) -> bool {
        self.caller.load(Ordering::SeqCst)
    }
    fn daemon_confined(&self) -> bool {
        self.daemon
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
        let req = serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        });
        let mut line = serde_json::to_string(&req).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        let mut resp = String::new();
        tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut resp))
            .await
            .expect("resposta do daemon demorou")
            .unwrap();
        serde_json::from_str(&resp).unwrap()
    }
}

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn octryx_bin() -> PathBuf {
    let octryx = Path::new(env!("CARGO_BIN_EXE_octryxd")).with_file_name("octryx");
    assert!(
        octryx.is_file(),
        "binário octryx ausente em {}; rode a suíte do workspace (cargo test --workspace)",
        octryx.display()
    );
    octryx
}

async fn wait_for_file(path: &Path) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while tokio::time::Instant::now() < deadline {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text.trim().to_string();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("arquivo {} não foi gravado", path.display());
}

struct World {
    _root: TempDir,
    _data: TempDir,
    daemon: DaemonHandle,
    probe: Arc<FakeProbe>,
    token: String,
    run_id: String,
}

impl World {
    async fn new(daemon_confined: bool, caller_confined: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        // Pasta curta: limite do caminho do socket Unix.
        let data = tempfile::Builder::new()
            .prefix("oxcnf")
            .tempdir_in("/tmp")
            .unwrap();
        let home = root.path().join("home");
        let repo = root.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let git = Command::new("git")
            .args(["init", "--quiet", "-b", "main"])
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        assert!(git.success());
        let agent = root.path().join("agent.sh");
        write_exec(
            &agent,
            "#!/bin/sh\nprintf '%s' \"$OCTRYX_SESSION_TOKEN\" > \"$TOK_OUT\"\nexec sleep 120\n",
        );
        fs::write(
            repo.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n\n[policy]\napproval_timeout_seconds = 30\nlead_sandbox = \"none\"\nworker_sandbox = \"none\"\n\n[agents.agent_fake]\ncommand = {:?}\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\", \"TMPDIR\", \"TOK_OUT\"]\n",
                agent.display().to_string()
            ),
        )
        .unwrap();
        // A sessão sobe como humano; a marca do chamador só vale depois.
        let probe = FakeProbe::new(daemon_confined, false);
        let daemon = start_daemon_with_probe_for_test(
            DaemonConfig {
                data_dir: data.path().to_path_buf(),
                rebuild_projections: false,
            },
            octryx_bin(),
            probe.clone(),
        )
        .await
        .unwrap();
        let tok_out = root.path().join("tok.txt");
        fs::write(&tok_out, "").unwrap();
        let mut rpc = RpcClient::connect(daemon.socket_path()).await;
        let resp = rpc
            .call(
                "session.spawn",
                serde_json::json!({
                    "profile": "agent_fake", "role": "lead", "workdir": repo,
                    "session_id": "cnf-lead", "cols": 80, "rows": 24,
                    "env": {
                        "PATH": std::env::var("PATH").unwrap_or_default(),
                        "HOME": home.display().to_string(),
                        "TMPDIR": home.display().to_string(),
                        "TOK_OUT": tok_out.display().to_string(),
                    },
                }),
            )
            .await;
        assert!(resp.get("error").is_none(), "{resp:?}");
        let token = wait_for_file(&tok_out).await;
        probe.caller.store(caller_confined, Ordering::SeqCst);
        Self {
            _root: root,
            _data: data,
            daemon,
            probe,
            token,
            run_id: "run-cnf-lead".into(),
        }
    }

    async fn client(&self) -> RpcClient {
        RpcClient::connect(self.daemon.socket_path()).await
    }

    fn hook_params(&self, command: &str) -> Value {
        serde_json::json!({
            "token": self.token, "harness": "claude-code", "event": "PreToolUse",
            "payload": { "tool_name": "Bash", "tool_input": { "command": command } },
        })
    }

    fn human_calls(&self) -> Vec<(&'static str, Value)> {
        vec![
            (
                "approval.decide",
                serde_json::json!({ "approval_id": "ap-1", "approve": true }),
            ),
            (
                "policy.apply",
                serde_json::json!({ "run_id": self.run_id, "yes": true }),
            ),
            (
                "run.pause",
                serde_json::json!({ "run_id": self.run_id, "reason": "user_pause" }),
            ),
            ("system.stop_all", serde_json::json!({})),
        ]
    }
}

fn is_forbidden(resp: &Value) -> bool {
    resp["error"]["code"] == ERR_FORBIDDEN
}

#[tokio::test]
async fn confined_caller_without_session_is_denied_human_actions_but_keeps_agent_and_read_methods()
{
    let w = World::new(false, true).await;
    let mut c = w.client().await;
    for (method, params) in w.human_calls() {
        let resp = c.call(method, params).await;
        assert!(is_forbidden(&resp), "{method} deveria ser negado: {resp:?}");
        let msg = resp["error"]["message"].as_str().unwrap();
        assert!(msg.contains("fora do sandbox"), "{method}: {msg}");
    }
    // O token da sessão junto não muda nada: o chamador continua confinado.
    let resp = c
        .call(
            "run.pause",
            serde_json::json!({ "run_id": w.run_id, "token": w.token }),
        )
        .await;
    assert!(is_forbidden(&resp), "{resp:?}");

    // Hook, whoami, leitura e ping seguem aceitos.
    let resp = c
        .call(METHOD_AGENT_WHOAMI, serde_json::json!({ "token": w.token }))
        .await;
    assert!(resp.get("error").is_none(), "{resp:?}");
    let resp = c.call(METHOD_HOOK_REPORT, w.hook_params("echo oi")).await;
    assert!(resp.get("error").is_none(), "{resp:?}");
    for method in ["system.ping", "session.list", "run.list", "approval.list"] {
        let resp = c.call(method, serde_json::json!({})).await;
        assert!(resp.get("error").is_none(), "{method}: {resp:?}");
    }
    // Nada foi parado pelo `system.stop_all` negado.
    let list = c.call("session.list", serde_json::json!({})).await;
    assert!(
        list.to_string().contains("cnf-lead"),
        "sessão sumiu: {list:?}"
    );
    w.daemon.shutdown().await.unwrap();
}

/// Abre um pedido de aprovação pelo hook do lead e devolve o id e a tarefa do hook.
async fn open_approval(w: &World) -> (String, tokio::task::JoinHandle<Value>) {
    let sock = w.daemon.socket_path().to_path_buf();
    let params = w.hook_params("terraform destroy");
    let hook = tokio::spawn(async move {
        RpcClient::connect(&sock)
            .await
            .call(METHOD_HOOK_REPORT, params)
            .await
    });
    let mut c = w.client().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let list = c.call("approval.list", serde_json::json!({})).await;
        if let Some(first) = list["result"]["pending"].get(0) {
            return (first["approval_id"].as_str().unwrap().to_string(), hook);
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "pedido não apareceu"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn ordinary_human_caller_still_decides() {
    let w = World::new(false, false).await;
    let (id, hook) = open_approval(&w).await;
    let mut human = w.client().await;
    let resp = human
        .call(
            "approval.decide",
            serde_json::json!({ "approval_id": id, "approve": false, "note": "negado" }),
        )
        .await;
    assert!(resp.get("error").is_none(), "{resp:?}");
    let hook_resp = hook.await.unwrap();
    assert!(hook_resp.get("error").is_none(), "{hook_resp:?}");
    w.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn confined_caller_cannot_decide_a_real_pending_approval() {
    let w = World::new(false, false).await;
    let (id, hook) = open_approval(&w).await;
    // Mesmo pedido real, agora com um chamador confinado.
    w.probe.caller.store(true, Ordering::SeqCst);
    let mut agent = w.client().await;
    let resp = agent
        .call(
            "approval.decide",
            serde_json::json!({ "approval_id": id, "approve": true }),
        )
        .await;
    assert!(is_forbidden(&resp), "{resp:?}");
    assert!(!hook.is_finished(), "o hook foi liberado sem decisão");
    w.probe.caller.store(false, Ordering::SeqCst);
    let mut human = w.client().await;
    let resp = human
        .call(
            "approval.decide",
            serde_json::json!({ "approval_id": id, "approve": false }),
        )
        .await;
    assert!(resp.get("error").is_none(), "{resp:?}");
    hook.await.unwrap();
    w.daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn confined_daemon_falls_back_to_process_tree_and_still_accepts_the_caller() {
    // Daemon confinado: a marca não distingue ninguém, então o chamador sem sessão segue humano.
    let w = World::new(true, true).await;
    let (id, hook) = open_approval(&w).await;
    let mut human = w.client().await;
    let resp = human
        .call(
            "approval.decide",
            serde_json::json!({ "approval_id": id, "approve": false }),
        )
        .await;
    assert!(resp.get("error").is_none(), "{resp:?}");
    hook.await.unwrap();
    w.daemon.shutdown().await.unwrap();
}

/// Conecta, deixa um filho com o descritor e morre. O filho espera o pai sumir e chama o daemon.
const DEAD_PEER_SCRIPT: &str = r#"
import json, os, socket, sys, time
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sys.argv[1])
parent = os.getpid()
if os.fork() == 0:
    while os.getppid() == parent:
        time.sleep(0.05)
    time.sleep(1.0)
    req = {"jsonrpc": "2.0", "id": 1, "method": sys.argv[2], "params": json.loads(sys.argv[3])}
    s.sendall((json.dumps(req) + "\n").encode())
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(65536)
        if not chunk:
            break
        buf += chunk
    sys.stdout.write(buf.decode())
    sys.stdout.flush()
os._exit(0)
"#;

#[tokio::test]
async fn peer_that_died_after_connecting_is_denied_even_when_daemon_is_confined() {
    for daemon_confined in [false, true] {
        let w = World::new(daemon_confined, false).await;
        let sock = w.daemon.socket_path().to_path_buf();
        for (method, params) in [
            (
                "approval.decide",
                serde_json::json!({ "approval_id": "ap-1", "approve": true }),
            ),
            ("system.stop_all", serde_json::json!({})),
            ("system.ping", serde_json::json!({})),
        ] {
            let mut parent = Command::new("python3")
                .args(["-c", DEAD_PEER_SCRIPT])
                .arg(&sock)
                .arg(method)
                .arg(params.to_string())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // Reapa o pai logo: um zumbi ainda "existiria" para o kill(pid, 0).
            parent.wait().unwrap();
            let out = tokio::task::spawn_blocking(move || {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut parent.stdout.take().unwrap(), &mut text)
                    .unwrap();
                text
            })
            .await
            .unwrap();
            let resp: Value = serde_json::from_str(out.trim())
                .unwrap_or_else(|e| panic!("resposta inválida de {method}: {e}: {out:?}"));
            if method == "system.ping" {
                assert!(resp.get("error").is_none(), "{method}: {resp:?}");
            } else {
                assert!(
                    is_forbidden(&resp),
                    "{method} (daemon confinado={daemon_confined}) deveria ser negado: {resp:?}"
                );
            }
        }
        w.daemon.shutdown().await.unwrap();
    }
}

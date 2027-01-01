use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::api::{
    ERR_FORBIDDEN, METHOD_AGENT_STATUS, METHOD_AGENT_WHOAMI, METHOD_RUN_LIST, METHOD_SESSION_GET,
    METHOD_SESSION_KILL, METHOD_SESSION_SPAWN, METHOD_SYSTEM_STOP_ALL, RunStatus, SessionInfo,
    SessionSpawnResult,
};
use octryx_core::{Event, Limits, Task, TaskId, TaskStatus};
use octryxd::{DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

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

fn sample_task(id: &str, run_id: &str) -> Task {
    Task {
        id: TaskId::new(id).unwrap(),
        run_id: Some(octryx_core::RunId::new(run_id).unwrap()),
        parent: None,
        assignee: None,
        repo: ".".to_string(),
        base_ref: "main".to_string(),
        base_ref_explicit: false,
        delivery: None,
        goal: "Garantir que sessões não chamam ações humanas".to_string(),
        context: None,
        acceptance: vec!["ERR_FORBIDDEN emitido".to_string()],
        allowed_paths: vec!["src/**".to_string()],
        checks: vec!["true".to_string()],
        limits: Limits::default(),
    }
}

async fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = fs::read_to_string(path)
            && !content.trim().is_empty()
        {
            return content;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timeout aguardando arquivo '{}'", path.display());
}

#[tokio::test]
async fn session_blocks_human_actions_with_audit_and_allows_reads_and_agent_methods() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let script = workdir.join("fake_agent.py");
        write_exec_script(
            &script,
            r#"#!/usr/bin/env python3
import json, os, socket, sys, time

sock_path = os.environ["SOCK_PATH"]
token = os.environ["OCTRYX_SESSION_TOKEN"]
task_id = os.environ["TARGET_TASK"]
target_session = os.environ["TARGET_SESSION"]
run_id = os.environ["TARGET_RUN"]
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
    "forbidden": {
        "task.cancel": rpc_call("task.cancel", {"task_id": task_id}),
        "task.resume": rpc_call("task.resume", {"task_id": task_id, "reason": "retry"}),
        "policy.apply": rpc_call("policy.apply", {"run_id": run_id, "yes": True}),
        "session.kill": rpc_call("session.kill", {"session_id": target_session}),
        "session.attach": rpc_call("session.attach", {"session_id": target_session, "cols": 80, "rows": 24}),
        "system.stop_all": rpc_call("system.stop_all", {}),
        "run.resume": rpc_call("run.resume", {"run_id": run_id, "cols": 80, "rows": 24}),
        "approval.decide": rpc_call("approval.decide", {"approval_id": "ap-1", "approve": True}),
        "run.end_with_run_id": rpc_call("run.end", {"run_id": run_id}),
        "run.end_with_both": rpc_call("run.end", {"token": token, "run_id": run_id}),
        "run.pause_with_run_id": rpc_call("run.pause", {"run_id": run_id, "reason": "user_pause"}),
    },
    "allowed": {
        "task.get": rpc_call("task.get", {"task_id": task_id}),
        "run.list": rpc_call("run.list", {}),
        "agent.whoami": rpc_call("agent.whoami", {"token": token}),
        "agent.status": rpc_call("agent.status", {"token": token}),
    },
}

tmp_out = out_path + ".tmp"
with open(tmp_out, "w") as f:
    json.dump(results, f)
os.replace(tmp_out, out_path)

sys.stdout.write("ready\n")
sys.stdout.flush()
time.sleep(10)
"#,
        );

        let sleeper = workdir.join("sleeper.py");
        write_exec_script(
            &sleeper,
            r#"#!/usr/bin/env python3
import time
time.sleep(15)
"#,
        );

        fs::write(
            workdir.join("octryx.toml"),
            format!(
                r#"[notify]
command = []

[agents.fake]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "SOCK_PATH", "TARGET_TASK", "TARGET_SESSION", "TARGET_RUN", "OUT_JSON"]

[agents.sleeper]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH"]
"#,
                script.display(),
                sleeper.display(),
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut human = RpcClient::connect(daemon.socket_path()).await;

        let target_spawn: SessionSpawnResult = serde_json::from_value(
            human
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": "sleeper",
                        "role": "lead",
                        "session_id": "sec-lead",
                        "workdir": workdir,
                        "cols": 80,
                        "rows": 24,
                    }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        let run_id = format!("run-{}", target_spawn.session_id);

        let create_resp = human
            .call(
                "task.create",
                serde_json::json!({ "task": sample_task("T-SEC-1", &run_id) }),
            )
            .await;
        assert!(create_resp.get("error").is_none(), "{create_resp:?}");

        let out_json = out_tmp.path().join("agent_results.json");
        let agent_spawn: SessionSpawnResult = serde_json::from_value(
            human
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": "fake",
                        "role": "worker",
                        "session_id": "sec-worker",
                        "workdir": workdir,
                        "cols": 80,
                        "rows": 24,
                        "env": {
                            "SOCK_PATH": daemon.socket_path().display().to_string(),
                            "TARGET_TASK": "T-SEC-1",
                            "TARGET_SESSION": target_spawn.session_id.as_str(),
                            "TARGET_RUN": run_id,
                            "OUT_JSON": out_json.display().to_string(),
                        }
                    }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();

        let raw = wait_for_file(&out_json, Duration::from_secs(8)).await;
        let parsed: Value = serde_json::from_str(&raw).unwrap();

        let forbidden_map = parsed["forbidden"].as_object().unwrap();
        for (name, resp) in forbidden_map {
            assert_eq!(
                resp["error"]["code"], ERR_FORBIDDEN,
                "método '{name}' deveria retornar ERR_FORBIDDEN; obtido: {resp:?}"
            );
        }

        let allowed_map = parsed["allowed"].as_object().unwrap();
        assert!(
            allowed_map["task.get"].get("error").is_none(),
            "task.get falhou: {:?}",
            allowed_map["task.get"]
        );
        assert_eq!(allowed_map["task.get"]["result"]["task_id"], "T-SEC-1");

        assert!(
            allowed_map[METHOD_RUN_LIST].get("error").is_none(),
            "run.list falhou: {:?}",
            allowed_map[METHOD_RUN_LIST]
        );
        assert!(allowed_map[METHOD_RUN_LIST]["result"].is_array());

        assert!(
            allowed_map[METHOD_AGENT_WHOAMI].get("error").is_none(),
            "agent.whoami falhou: {:?}",
            allowed_map[METHOD_AGENT_WHOAMI]
        );
        assert_eq!(
            allowed_map[METHOD_AGENT_WHOAMI]["result"]["session_id"],
            agent_spawn.session_id.as_str()
        );

        assert!(
            allowed_map[METHOD_AGENT_STATUS].get("error").is_none(),
            "agent.status falhou: {:?}",
            allowed_map[METHOD_AGENT_STATUS]
        );

        // Um evento de auditoria security.<sessão>.forbidden por chamada bloqueada.
        let audit_resp = human
            .call(
                "events.list",
                serde_json::json!({
                    "filter": format!("security.{}.forbidden", agent_spawn.session_id),
                    "limit": 50,
                }),
            )
            .await;
        assert!(audit_resp.get("error").is_none(), "{audit_resp:?}");
        let audit_events: Vec<Event> =
            serde_json::from_value(audit_resp["result"].clone()).unwrap();
        assert_eq!(
            audit_events.len(),
            forbidden_map.len(),
            "esperava 1 evento de auditoria por chamada bloqueada; obtido: {audit_events:?}"
        );

        // Nenhum efeito colateral: task não foi cancelada, sessão alvo continua viva, run continua ACTIVE.
        let task_after = human
            .call("task.get", serde_json::json!({ "task_id": "T-SEC-1" }))
            .await;
        let status: TaskStatus =
            serde_json::from_value(task_after["result"]["status"].clone()).unwrap();
        assert_eq!(status, TaskStatus::Created);

        let target_info: SessionInfo = serde_json::from_value(
            human
                .call(
                    METHOD_SESSION_GET,
                    serde_json::json!({ "session_id": target_spawn.session_id }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(!matches!(
            target_info.state,
            octryx_core::SessionState::Exited { .. }
        ));

        let runs: Vec<octryx_core::api::RunInfo> = serde_json::from_value(
            human
                .call(METHOD_RUN_LIST, serde_json::json!({}))
                .await["result"]
                .clone(),
        )
        .unwrap();
        assert!(
            runs.iter()
                .any(|r| r.run_id.as_str() == run_id && r.status == RunStatus::Active)
        );

        // O humano (processo do teste, fora da sessão) continua com acesso total.
        let cancel_ok = human
            .call(
                "task.cancel",
                serde_json::json!({ "task_id": "T-SEC-1", "reason": "cancelamento humano" }),
            )
            .await;
        assert!(cancel_ok.get("error").is_none(), "{cancel_ok:?}");

        let stop_ok = human
            .call(
                METHOD_SYSTEM_STOP_ALL,
                serde_json::json!({ "reason": "fim do teste" }),
            )
            .await;
        assert!(stop_ok.get("error").is_none(), "{stop_ok:?}");

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste security_api excedeu timeout");
}

#[tokio::test]
async fn setsid_inside_session_is_still_recognized_via_ppid_chain() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let script = workdir.join("setsid_caller.py");
        write_exec_script(
            &script,
            r#"#!/usr/bin/env python3
import json, os, socket, subprocess, sys, time

sock_path = os.environ["SOCK_PATH"]
out_path = os.environ["OUT_JSON"]

child_code = """
import json, os, socket
os.setsid()
sid = os.getsid(0)
pid = os.getpid()
assert sid == pid, f"esperava nova sessão do SO: sid={sid} pid={pid}"

def rpc_call(method, params):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(5.0)
    s.connect(os.environ["SOCK_PATH"])
    req = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    s.sendall((json.dumps(req) + "\\n").encode("utf-8"))
    buf = b""
    while b"\\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk
    s.close()
    return json.loads(buf.decode("utf-8").splitlines()[0])

res = {
    "sid": sid,
    "pid": pid,
    "task.cancel": rpc_call("task.cancel", {"task_id": "T-NOPE"}),
    "session.kill": rpc_call("session.kill", {"session_id": "s-nope"}),
    "system.stop_all": rpc_call("system.stop_all", {}),
}
tmp_out = os.environ["OUT_JSON"] + ".tmp"
with open(tmp_out, "w") as f:
    json.dump(res, f)
os.replace(tmp_out, os.environ["OUT_JSON"])
"""

subprocess.run([sys.executable, "-c", child_code], check=True)
time.sleep(10)
"#,
        );

        fs::write(
            workdir.join("octryx.toml"),
            format!(
                r#"[notify]
command = []

[agents.setsid]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "SOCK_PATH", "OUT_JSON"]
"#,
                script.display(),
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut human = RpcClient::connect(daemon.socket_path()).await;

        let out_json = out_tmp.path().join("setsid_results.json");
        let spawn_res: SessionSpawnResult = serde_json::from_value(
            human
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": "setsid",
                        "role": "worker",
                        "session_id": "sec-setsid",
                        "workdir": workdir,
                        "cols": 80,
                        "rows": 24,
                        "env": {
                            // Sem PATH, o Python no Linux deixa sys.executable vazio.
                            "PATH": std::env::var("PATH").unwrap_or_default(),
                            "SOCK_PATH": daemon.socket_path().display().to_string(),
                            "OUT_JSON": out_json.display().to_string(),
                        }
                    }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();

        let raw = wait_for_file(&out_json, Duration::from_secs(8)).await;
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        assert_ne!(
            parsed["sid"].as_u64().unwrap(),
            u64::from(spawn_res.pid),
            "filho deve estar em uma nova sessão do SO (os.setsid)"
        );

        for method in ["task.cancel", "session.kill", "system.stop_all"] {
            assert_eq!(
                parsed[method]["error"]["code"], ERR_FORBIDDEN,
                "chamada após os.setsid() para '{method}' deve retornar ERR_FORBIDDEN: {parsed:?}"
            );
        }

        let audit_resp = human
            .call(
                "events.list",
                serde_json::json!({
                    "filter": format!("security.{}.forbidden", spawn_res.session_id),
                    "limit": 20,
                }),
            )
            .await;
        let audit_events: Vec<Event> =
            serde_json::from_value(audit_resp["result"].clone()).unwrap();
        assert_eq!(audit_events.len(), 3);

        let _ = human
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": spawn_res.session_id }),
            )
            .await;
        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste setsid excedeu timeout");
}

#[tokio::test]
async fn lead_can_end_own_run_with_token_while_worker_token_is_forbidden() {
    tokio::time::timeout(Duration::from_secs(20), async {
        let data_dir = TempDir::new().unwrap();
        let out_tmp = TempDir::new().unwrap();
        let workdir_tmp = TempDir::new().unwrap();
        let workdir = workdir_tmp.path();
        git_init(workdir);

        let script = workdir.join("token_end_run.py");
        write_exec_script(
            &script,
            r#"#!/usr/bin/env python3
import json, os, socket, time

sock_path = os.environ["SOCK_PATH"]
token = os.environ["OCTRYX_SESSION_TOKEN"]
out_path = os.environ["OUT_JSON"]

s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(8.0)
s.connect(sock_path)
req = {"jsonrpc": "2.0", "id": 1, "method": "run.end", "params": {"token": token}}
s.sendall((json.dumps(req) + "\n").encode("utf-8"))
buf = b""
while b"\n" not in buf:
    chunk = s.recv(4096)
    if not chunk:
        break
    buf += chunk
s.close()
resp = json.loads(buf.decode("utf-8").splitlines()[0])

tmp_out = out_path + ".tmp"
with open(tmp_out, "w") as f:
    json.dump(resp, f)
os.replace(tmp_out, out_path)
time.sleep(5)
"#,
        );

        let sleeper = workdir.join("sleeper.py");
        write_exec_script(
            &sleeper,
            "#!/usr/bin/env python3\nimport time\ntime.sleep(15)\n",
        );

        fs::write(
            workdir.join("octryx.toml"),
            format!(
                r#"[policy]
lead_sandbox = "none"

[notify]
command = []

[pause]
grace_seconds = 1

[agents.ender]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH", "SOCK_PATH", "OUT_JSON"]

[agents.sleeper]
command = "{}"
adapter = "pty-generic"
env_allow = ["PATH"]
"#,
                script.display(),
                sleeper.display(),
            ),
        )
        .unwrap();

        let daemon = start_daemon(DaemonConfig {
            data_dir: data_dir.path().to_path_buf(),
            rebuild_projections: false,
        })
        .await
        .unwrap();
        let mut human = RpcClient::connect(daemon.socket_path()).await;

        // 1. Worker com token não tem permissão de end_run -> ERR_FORBIDDEN.
        let worker_out = out_tmp.path().join("worker_end.json");
        let worker_spawn: SessionSpawnResult = serde_json::from_value(
            human
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": "ender",
                        "role": "worker",
                        "session_id": "w-end",
                        "workdir": workdir,
                        "cols": 80,
                        "rows": 24,
                        "env": {
                            "SOCK_PATH": daemon.socket_path().display().to_string(),
                            "OUT_JSON": worker_out.display().to_string(),
                        }
                    }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        let worker_resp: Value =
            serde_json::from_str(&wait_for_file(&worker_out, Duration::from_secs(8)).await)
                .unwrap();
        assert_eq!(worker_resp["error"]["code"], ERR_FORBIDDEN);
        let _ = human
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": worker_spawn.session_id }),
            )
            .await;

        // 2. Lead com próprio token encerra a própria run com sucesso.
        let lead_out = data_dir.path().join("lead_end.json");
        let lead_spawn: SessionSpawnResult = serde_json::from_value(
            human
                .call(
                    METHOD_SESSION_SPAWN,
                    serde_json::json!({
                        "profile": "ender",
                        "role": "lead",
                        "session_id": "lead-end",
                        "workdir": workdir,
                        "cols": 80,
                        "rows": 24,
                        "env": {
                            "SOCK_PATH": daemon.socket_path().display().to_string(),
                            "OUT_JSON": lead_out.display().to_string(),
                        }
                    }),
                )
                .await["result"]
                .clone(),
        )
        .unwrap();
        let lead_resp: Value =
            serde_json::from_str(&wait_for_file(&lead_out, Duration::from_secs(8)).await).unwrap();
        assert!(
            lead_resp.get("error").is_none(),
            "lead run.end falhou: {lead_resp:?}"
        );
        assert_eq!(lead_resp["result"]["status"], "ENDED");
        assert_eq!(
            lead_resp["result"]["run_id"],
            format!("run-{}", lead_spawn.session_id)
        );

        daemon.shutdown().await.unwrap();
    })
    .await
    .expect("teste lead_can_end_own_run_with_token excedeu timeout");
}

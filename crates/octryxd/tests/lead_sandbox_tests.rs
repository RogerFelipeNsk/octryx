use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use octryx_core::api::{
    AgentSpawnParams, METHOD_RUN_PAUSE, METHOD_RUN_RESUME, METHOD_SESSION_GET, METHOD_SESSION_KILL,
    METHOD_SESSION_SPAWN, PauseReason,
};
use octryxd::runs::RunStartedPayload;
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
        tokio::time::timeout(
            Duration::from_secs(10),
            self.reader.read_line(&mut response),
        )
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

fn init_git_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .current_dir(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "init",
            ])
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn no_sandbox_is_rejected_for_worker_and_absent_from_agent_spawn() {
    assert!(
        serde_json::from_value::<AgentSpawnParams>(serde_json::json!({
            "token": "tok",
            "profile": "fake",
            "no_sandbox": true,
        }))
        .is_err(),
        "agent.spawn não pode aceitar no_sandbox"
    );

    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let workdir = root.path().join("work");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&workdir).unwrap();
    let script = workdir.join("fake.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[policy]\nworker_sandbox = \"none\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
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
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let res = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake",
                "role": "worker",
                "workdir": workdir,
                "session_id": "w-no-sb",
                "no_sandbox": true,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    let err = res["error"]["message"].as_str().unwrap_or("");
    assert!(err.contains("no_sandbox"), "{res:?}");
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn lead_sandbox_none_and_no_sandbox_skip_sandbox_even_when_exec_missing() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let workdir_none = root.path().join("work-none");
    let workdir_flag = root.path().join("work-flag");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&workdir_none).unwrap();
    fs::create_dir_all(&workdir_flag).unwrap();
    let script = root.path().join("fake-lead.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");
    fs::write(
        workdir_none.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[policy]\nlead_sandbox = \"none\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ),
    )
    .unwrap();
    fs::write(
        workdir_flag.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[policy]\nlead_sandbox = \"os\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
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
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(root.path().join("missing-sandbox-exec")));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    for (sid, wd, no_sb, expected_reason) in [
        ("lead-cfg-none", &workdir_none, false, "lead_sandbox=none"),
        ("lead-flag-none", &workdir_flag, true, "--no-sandbox"),
    ] {
        let spawned = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "fake",
                    "role": "lead",
                    "workdir": wd,
                    "session_id": sid,
                    "no_sandbox": no_sb,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        assert!(spawned.get("error").is_none(), "{sid}: {spawned:?}");
        let info = rpc
            .call(METHOD_SESSION_GET, serde_json::json!({ "session_id": sid }))
            .await;
        assert_eq!(info["result"]["sandbox"]["kind"], "none");
        assert!(
            info["result"]["sandbox"]["reason"]
                .as_str()
                .unwrap()
                .contains(expected_reason),
            "{info:?}"
        );
        assert!(!data_dir.join(format!("sandbox/{sid}.sb")).exists());
        let _ = rpc
            .call(
                METHOD_SESSION_KILL,
                serde_json::json!({ "session_id": sid, "grace_ms": 50 }),
            )
            .await;
    }
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn unavailable_sandbox_refuses_lead_and_worker_auto_and_os() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let workdir = root.path().join("work");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&workdir).unwrap();
    let script = workdir.join("fake.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[policy]\nworker_sandbox = \"auto\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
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
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(root.path().join("missing-sandbox-exec")));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let lead_res = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake",
                "role": "lead",
                "workdir": workdir,
                "session_id": "lead-missing",
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    let lead_err = lead_res["error"]["message"].as_str().unwrap_or("");
    assert!(
        lead_err.contains("--no-sandbox") && lead_err.contains("lead_sandbox = \"none\""),
        "{lead_res:?}"
    );

    let worker_res = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake",
                "role": "worker",
                "workdir": workdir,
                "session_id": "worker-auto-missing",
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    let worker_err = worker_res["error"]["message"].as_str().unwrap_or("");
    assert!(
        worker_err.contains("worker_sandbox=auto")
            && worker_err.contains("worker_sandbox = \"none\""),
        "{worker_res:?}"
    );
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn lead_sandbox_refuses_home_root_ancestor_and_git_repo_at_home() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    let home = root.path().join("home");
    let project = home.join("project");
    let sub = project.join("sub");
    fs::create_dir_all(&data_dir).unwrap();
    init_git_repo(&home);
    fs::create_dir_all(&sub).unwrap();
    let script = root.path().join("fake.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");
    for dir in [&home, &sub] {
        fs::write(
            dir.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n[policy]\nlead_sandbox = \"os\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
                script.display()
            ),
        )
        .unwrap();
    }

    let daemon = start_daemon(DaemonConfig {
        data_dir,
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;
    let env = BTreeMap::from([("HOME".to_string(), home.display().to_string())]);

    for (sid, wd) in [
        ("lead-home", home.as_path()),
        ("lead-root", Path::new("/")),
        ("lead-ancestor", root.path()),
        ("lead-sub-of-home-git", sub.as_path()),
    ] {
        let profile = if wd == home.as_path() || wd == sub.as_path() {
            "fake"
        } else {
            "claude"
        };
        let res = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": profile,
                    "role": "lead",
                    "workdir": wd,
                    "session_id": sid,
                    "env": env,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        let err = res["error"]["message"].as_str().unwrap_or("");
        assert!(err.contains("--no-sandbox"), "{sid}: {res:?}");
    }

    // Com --no-sandbox, HOME é aceito.
    let ok = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake",
                "role": "lead",
                "workdir": home,
                "session_id": "lead-home-no-sb",
                "env": env,
                "no_sandbox": true,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(ok.get("error").is_none(), "{ok:?}");
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": "lead-home-no-sb", "grace_ms": 50 }),
        )
        .await;
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn codex_lead_sandbox_matrix_in_daemon() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let script = root.path().join("fake-codex.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");

    let daemon = start_daemon(DaemonConfig {
        data_dir,
        rebuild_projections: false,
    })
    .await
    .unwrap();
    // Injeta binário ausente para distinguir com segurança quem entrou no caminho do sandbox
    // do Octryx sem depender de sandbox-exec aninhado.
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(root.path().join("missing-sandbox-exec")));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    let cases: &[(&str, &str, &[&str], bool)] = &[
        ("c-ww", "workspace-write", &[], false),
        ("c-ro", "read-only", &[], false),
        ("c-none", "none", &[], true),
        ("c-none-ro", "none", &["-s", "read-only"], false),
        ("c-none-eq-ww", "none", &["-s=workspace-write"], false),
        ("c-none-full", "none", &["--full-auto"], false),
        ("c-ww-yolo", "workspace-write", &["--yolo"], true),
        ("c-ro-dfa", "read-only", &["-s", "danger-full-access"], true),
    ];

    for (sid, codex_mode, extra, expects_octryx) in cases {
        let wd = root.path().join(sid);
        init_git_repo(&wd);
        fs::write(
            wd.join("octryx.toml"),
            format!(
                "[notify]\ncommand = []\n[policy]\nlead_sandbox = \"os\"\ncodex_lead_sandbox = \"{codex_mode}\"\n[agents.codex]\ncommand = \"{}\"\nadapter = \"codex\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
                script.display()
            ),
        )
        .unwrap();
        let res = rpc
            .call(
                METHOD_SESSION_SPAWN,
                serde_json::json!({
                    "profile": "codex",
                    "role": "lead",
                    "workdir": wd,
                    "session_id": sid,
                    "extra_args": extra,
                    "cols": 80,
                    "rows": 24,
                }),
            )
            .await;
        if *expects_octryx {
            let err = res["error"]["message"].as_str().unwrap_or("");
            assert!(
                err.contains("lead_sandbox=os") && err.contains("--no-sandbox"),
                "{sid}: esperava caminho Octryx, veio {res:?}"
            );
        } else {
            assert!(res.get("error").is_none(), "{sid}: {res:?}");
            let info = rpc
                .call(METHOD_SESSION_GET, serde_json::json!({ "session_id": sid }))
                .await;
            assert_eq!(info["result"]["sandbox"]["kind"], "harness", "{info:?}");
            assert!(
                info["result"]["sandbox"]["reason"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Codex"),
                "{info:?}"
            );
            let _ = rpc
                .call(
                    METHOD_SESSION_KILL,
                    serde_json::json!({ "session_id": sid, "grace_ms": 50 }),
                )
                .await;
        }
    }
    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn lead_sandbox_resume_preserves_choice_both_ways_and_legacy_defaults() {
    // 1. Run antiga sem `lead_no_sandbox` desserializa como false.
    let legacy: RunStartedPayload = serde_json::from_value(serde_json::json!({
        "run_id": "run-old",
        "lead_session_id": "old-lead",
        "profile": "fake",
        "workdir": "/tmp/p",
        "managed_worktree": false,
    }))
    .unwrap();
    assert!(!legacy.lead_no_sandbox);

    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let script = root.path().join("fake-lead.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.clone(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(root.path().join("missing-sandbox-exec")));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    // 2. Run aberta com no_sandbox=true e lead_sandbox=os: retomar mantém sem sandbox.
    let wd_no_sb = root.path().join("wd-no-sb");
    init_git_repo(&wd_no_sb);
    fs::write(
        wd_no_sb.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[pause]\ngrace_seconds = 1\n[policy]\nlead_sandbox = \"os\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ),
    )
    .unwrap();
    let sp = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake",
                "role": "lead",
                "workdir": wd_no_sb,
                "session_id": "lead-r-nosb",
                "no_sandbox": true,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(sp.get("error").is_none(), "{sp:?}");
    let paused = rpc
        .call(
            METHOD_RUN_PAUSE,
            serde_json::json!({ "run_id": "run-lead-r-nosb", "reason": PauseReason::UserPause }),
        )
        .await;
    assert!(paused.get("error").is_none(), "{paused:?}");
    let resumed = rpc
        .call(
            METHOD_RUN_RESUME,
            serde_json::json!({ "run_id": "run-lead-r-nosb", "cols": 80, "rows": 24 }),
        )
        .await;
    assert!(resumed.get("error").is_none(), "{resumed:?}");
    let new_lead = resumed["result"]["lead_session_id"].as_str().unwrap();
    let duplicate = rpc
        .call(
            METHOD_RUN_RESUME,
            serde_json::json!({"run_id":"run-lead-r-nosb","cols":80,"rows":24}),
        )
        .await;
    let message = duplicate["error"]["message"].as_str().unwrap();
    assert!(message.contains(&format!("octryx attach {new_lead}")));
    assert!(message.contains("octryx attach --run run-lead-r-nosb"));
    assert!(message.contains("octryx pause run-lead-r-nosb"));
    let info = rpc
        .call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": new_lead }),
        )
        .await;
    assert_eq!(info["result"]["sandbox"]["kind"], "none", "{info:?}");
    assert!(
        info["result"]["sandbox"]["reason"]
            .as_str()
            .unwrap()
            .contains("--no-sandbox"),
        "{info:?}"
    );
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": new_lead, "grace_ms": 50 }),
        )
        .await;

    // 3. Run aberta com sandbox ativo (Codex workspace-write -> Harness) e lead_sandbox=os:
    // mesmo trocando octryx.toml para lead_sandbox=none depois, retomar NÃO desliga o sandbox.
    let wd_sb = root.path().join("wd-sb");
    init_git_repo(&wd_sb);
    let toml_os = format!(
        "[notify]\ncommand = []\n[pause]\ngrace_seconds = 1\n[policy]\nlead_sandbox = \"os\"\ncodex_lead_sandbox = \"workspace-write\"\n[agents.codex]\ncommand = \"{}\"\nadapter = \"codex\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
        script.display()
    );
    fs::write(wd_sb.join("octryx.toml"), &toml_os).unwrap();
    let sp2 = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "codex",
                "role": "lead",
                "workdir": wd_sb,
                "session_id": "lead-r-sb",
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(sp2.get("error").is_none(), "{sp2:?}");
    let paused2 = rpc
        .call(
            METHOD_RUN_PAUSE,
            serde_json::json!({ "run_id": "run-lead-r-sb", "reason": PauseReason::UserPause }),
        )
        .await;
    assert!(paused2.get("error").is_none(), "{paused2:?}");
    fs::write(
        wd_sb.join("octryx.toml"),
        toml_os.replace("lead_sandbox = \"os\"", "lead_sandbox = \"none\""),
    )
    .unwrap();
    let resumed2 = rpc
        .call(
            METHOD_RUN_RESUME,
            serde_json::json!({ "run_id": "run-lead-r-sb", "cols": 80, "rows": 24 }),
        )
        .await;
    assert!(resumed2.get("error").is_none(), "{resumed2:?}");
    let new_lead2 = resumed2["result"]["lead_session_id"].as_str().unwrap();
    let info2 = rpc
        .call(
            METHOD_SESSION_GET,
            serde_json::json!({ "session_id": new_lead2 }),
        )
        .await;
    assert_eq!(info2["result"]["sandbox"]["kind"], "harness", "{info2:?}");
    let _ = rpc
        .call(
            METHOD_SESSION_KILL,
            serde_json::json!({ "session_id": new_lead2, "grace_ms": 50 }),
        )
        .await;

    daemon.shutdown().await.unwrap();
}

#[tokio::test]
async fn lead_sandbox_resume_rejects_conflicting_no_sandbox_choice() {
    let root = TempDir::new().unwrap();
    let data_dir = root.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();
    let script = root.path().join("fake-lead.sh");
    write_exec(&script, "#!/bin/sh\nsleep 30\n");

    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.clone(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    daemon
        .sessions()
        .set_sandbox_exec_path_for_test(Some(root.path().join("missing-sandbox-exec")));
    let mut rpc = RpcClient::connect(daemon.socket_path()).await;

    // Run 1: aberta com --no-sandbox; retomar com no_sandbox=false deve ser recusado.
    let wd1 = root.path().join("wd1");
    init_git_repo(&wd1);
    fs::write(
        wd1.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[pause]\ngrace_seconds = 1\n[policy]\nlead_sandbox = \"os\"\n[agents.fake]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ),
    )
    .unwrap();
    let sp1 = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "fake",
                "role": "lead",
                "workdir": wd1,
                "session_id": "lead-c-nosb",
                "no_sandbox": true,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(sp1.get("error").is_none(), "{sp1:?}");
    let p1 = rpc
        .call(
            METHOD_RUN_PAUSE,
            serde_json::json!({ "run_id": "run-lead-c-nosb", "reason": PauseReason::UserPause }),
        )
        .await;
    assert!(p1.get("error").is_none(), "{p1:?}");
    assert_eq!(p1["result"]["lead_no_sandbox"], true, "{p1:?}");

    let conflict1 = rpc
        .call(
            METHOD_RUN_RESUME,
            serde_json::json!({
                "run_id": "run-lead-c-nosb",
                "cols": 80,
                "rows": 24,
                "no_sandbox": false,
            }),
        )
        .await;
    let msg1 = conflict1["error"]["message"].as_str().unwrap_or("");
    assert!(msg1.contains("sem sandbox (--no-sandbox)"), "{conflict1:?}");
    assert!(msg1.contains("octryx fake"), "{conflict1:?}");
    assert!(msg1.contains("sem `--resume`"), "{conflict1:?}");
    let run1_after = daemon
        .sessions()
        .run_get(&octryx_core::RunId::new("run-lead-c-nosb").unwrap())
        .await
        .unwrap();
    assert_eq!(run1_after.status, octryx_core::api::RunStatus::Paused);

    // Run 2: aberta com sandbox (Codex workspace-write -> harness); retomar com no_sandbox=true deve ser recusado.
    let wd2 = root.path().join("wd2");
    init_git_repo(&wd2);
    fs::write(
        wd2.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n[pause]\ngrace_seconds = 1\n[policy]\nlead_sandbox = \"os\"\ncodex_lead_sandbox = \"workspace-write\"\n[agents.codex]\ncommand = \"{}\"\nadapter = \"codex\"\nenv_allow = [\"PATH\", \"HOME\"]\n",
            script.display()
        ),
    )
    .unwrap();
    let sp2 = rpc
        .call(
            METHOD_SESSION_SPAWN,
            serde_json::json!({
                "profile": "codex",
                "role": "lead",
                "workdir": wd2,
                "session_id": "lead-c-sb",
                "no_sandbox": false,
                "cols": 80,
                "rows": 24,
            }),
        )
        .await;
    assert!(sp2.get("error").is_none(), "{sp2:?}");
    let p2 = rpc
        .call(
            METHOD_RUN_PAUSE,
            serde_json::json!({ "run_id": "run-lead-c-sb", "reason": PauseReason::UserPause }),
        )
        .await;
    assert!(p2.get("error").is_none(), "{p2:?}");
    assert_eq!(p2["result"]["lead_no_sandbox"], false, "{p2:?}");

    let conflict2 = rpc
        .call(
            METHOD_RUN_RESUME,
            serde_json::json!({
                "run_id": "run-lead-c-sb",
                "cols": 80,
                "rows": 24,
                "no_sandbox": true,
            }),
        )
        .await;
    let msg2 = conflict2["error"]["message"].as_str().unwrap_or("");
    assert!(msg2.contains("com sandbox do Octryx"), "{conflict2:?}");
    assert!(msg2.contains("octryx codex --no-sandbox"), "{conflict2:?}");
    assert!(msg2.contains("sem `--resume`"), "{conflict2:?}");
    let run2_after = daemon
        .sessions()
        .run_get(&octryx_core::RunId::new("run-lead-c-sb").unwrap())
        .await
        .unwrap();
    assert_eq!(run2_after.status, octryx_core::api::RunStatus::Paused);

    daemon.shutdown().await.unwrap();
}

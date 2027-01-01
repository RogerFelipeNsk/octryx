use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    process::Command,
};

fn snapshot(flag: &str) -> String {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let listener = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        for line in BufReader::new(stream.try_clone().unwrap()).lines() {
            let req: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let result = match req["method"].as_str().unwrap() {
                "run.list" => json!([
                    {"run_id":"r1","status":"ACTIVE","workdir":"/private/Aurora","sessions":["a"],"lead_session_id":"a"},
                    {"run_id":"r2","status":"ACTIVE","workdir":"/private/Farol","sessions":["b"],"lead_session_id":"b"}
                ]),
                "run.inspect" => {
                    let run = &req["params"]["run_id"];
                    let id = if run == "r1" { "a" } else { "b" };
                    json!({"run_id":run,"status":"ACTIVE","lead":id,
                        "sessions":[{"id":id,"profile":"kiro\u{1b}[2J","role":"lead","state":{"state":"needs_attention"},"activity":{"last_signal":"terminal_wait","signal_age_ms":42000}},
                        {"id":"old","profile":"retired","role":"worker","state":{"state":"busy"}}],
                        "tasks":[{"id":"done","status":"APPROVED","round":1,"orphan":false},{"id":"task","status":"IN_PROGRESS","round":1,"orphan":true}]})
                }
                "approval.list" => json!({"pending":[
                    {"approval_id":"later","session_id":"a","expires_at":"2099-01-01T00:00:00Z","command":"SECRET"},
                    {"approval_id":"first","session_id":"a","expires_at":"2000-01-01T00:00:00Z","summary":"SECRET"}
                ]}),
                other => panic!("unexpected RPC {other}"),
            };
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":req["id"],"result":result})
            )
            .unwrap();
        }
    });
    let output = Command::new(env!("CARGO_BIN_EXE_octryx"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(["monitor", flag])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    for forbidden in ["SECRET", "private", "retired", "done", "\x1b"] {
        assert!(!text.contains(forbidden), "{text}");
    }
    text
}

#[test]
fn queue_and_team_across_projects() {
    let text = snapshot("--once");
    assert!(text.contains("2 runs  ·  5 pendências"), "{text}");
    assert!(text.contains("Aurora  hook expirado"));
    assert!(text.contains("Farol  needs_attention"));
    assert!(text.contains("terminal_wait há 42s"));
    assert!(text.contains("sem worker"));
}
#[test]
fn json_uses_only_monitor_fields() {
    let value: Value = serde_json::from_str(&snapshot("--json")).unwrap();
    assert_eq!(value["approvals"][0]["approval_id"], "first");
    assert_eq!(value["runs"][1]["project"], "Farol");
}

use octryx_core::{ScreenView, api::AttachFrame};
use octryx_pty::{PtySession, SpawnSpec};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Fake {
    pauses: bool,
    ended: Vec<String>,
    resumed: Vec<String>,
    truncated: bool,
    as_agent: bool,
    long: bool,
    changed: bool,
    exited: bool,
    resolved: bool,
    decisions: Vec<Value>,
    detached: bool,
}

fn start(fake: Fake) -> (PtySession, Arc<Mutex<Fake>>, tempfile::TempDir) {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let listener = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let as_agent = fake.as_agent;
    let state = Arc::new(Mutex::new(fake));
    let weak = Arc::downgrade(&state);
    std::thread::spawn(move || {
        while let Some(state) = weak.upgrade() {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                let req: Value = serde_json::from_str(&line).unwrap();
                line.clear();
                let mut f = state.lock().unwrap();
                let method = req["method"].as_str().unwrap();
                let result = match method {
                    "run.list" => {
                        let mut runs = vec![
                            json!({"run_id":"r1","status":"ACTIVE","workdir":"/tmp/Aurora","sessions":["bob"],"lead_session_id":"bob"}),
                        ];
                        if f.pauses {
                            for id in ["p1", "p2"] {
                                let status = if f.ended.iter().any(|s| s == id) {
                                    "ENDED"
                                } else if f.resumed.iter().any(|s| s == id) {
                                    "ACTIVE"
                                } else {
                                    "PAUSED"
                                };
                                runs.push(json!({"run_id":id,"status":status,"workdir":"/tmp/Farol","sessions":[],"lead_session_id":"alice",
                                    "manifest":{"run_id":id,"paused_at":"2026-10-11T12:00:00Z","reason":"user_pause","clean":true,
                                    "lead":{"session_id":"alice","profile":"codex","role":"lead","workdir":"/tmp/Farol","last_state":{"state":"idle"}},
                                    "sessions":[],"pending_inbox":{},"elapsed_minutes":{}}}));
                            }
                        }
                        Value::Array(runs)
                    }
                    "run.inspect" => {
                        let id = req["params"]["run_id"].as_str().unwrap();
                        let status = if id == "r1" || f.resumed.iter().any(|s| s == id) {
                            "ACTIVE"
                        } else {
                            "PAUSED"
                        };
                        json!({"run_id":id,"status":status,"lead":"bob","sessions":[{"id":"bob","role":"lead","profile":"kiro","state":{"state":"idle"}}],"tasks":[]})
                    }
                    "run.end" => {
                        let id = req["params"]["run_id"].as_str().unwrap();
                        assert_eq!(req["params"]["expected_paused_at"], "2026-10-11T12:00:00Z");
                        assert_ne!(id, "r1");
                        f.ended.push(id.into());
                        json!({"run_id":id,"status":"ENDED"})
                    }
                    "run.resume" => {
                        let id = req["params"]["run_id"].as_str().unwrap();
                        f.resumed.push(id.into());
                        json!({"run_id":id,"lead_session_id":"alice","sessions":["alice"],"divergences":[]})
                    }
                    "session.get" | "session.attach" => {
                        assert_eq!(req["params"]["session_id"], "bob");
                        json!({"session_id":"bob","profile":"kiro","adapter":"pty-generic","role":"lead","state":if f.exited {json!({"state":"exited","code":0})} else {json!({"state":"idle"})},"workdir":"/tmp","started_at":"2026-01-01T00:00:00Z","attached_clients":0})
                    }
                    "approval.list" if f.resolved || !f.decisions.is_empty() => {
                        json!({"pending":[]})
                    }
                    "approval.list" => {
                        json!({"pending":[{"approval_id":"apr-1","session_id":"bob","role":"lead","tool":"Bash","summary":"test","command":if f.changed{"changed".into()}else if f.long {"x".repeat(1000)}else{String::from("cargo test")},"command_truncated":f.truncated,"requested_at":"2020-01-01T00:00:00Z","expires_at":"2099-01-01T00:00:00Z"}]})
                    }
                    "approval.decide" => {
                        f.decisions.push(req["params"].clone());
                        json!({"approval_id":"apr-1","approved":req["params"]["approve"],"note":null,"decided_by":"human"})
                    }
                    _ => panic!("{method}"),
                };
                drop(f);
                writeln!(
                    stream,
                    "{}",
                    json!({"jsonrpc":"2.0","id":req["id"],"result":result})
                )
                .unwrap();
                if method == "session.attach" {
                    stream
                        .write_all(&AttachFrame::Data(b"PTY-BOB".to_vec()).encode())
                        .unwrap();
                    let mut buf = Vec::new();
                    loop {
                        use std::io::Read;
                        let mut b = [0];
                        reader.read_exact(&mut b).unwrap();
                        buf.push(b[0]);
                        if let Some((frame, _)) = AttachFrame::decode(&buf).unwrap() {
                            assert!(!matches!(frame, AttachFrame::Data(_)));
                            if frame == AttachFrame::Detach {
                                state.lock().unwrap().detached = true;
                                break;
                            }
                            buf.clear();
                        }
                    }
                    break;
                }
            }
        }
    });
    let path = dir.path().display().to_string();
    let mut env = vec![
        ("HOME".into(), path.clone()),
        ("TERM".into(), "xterm-256color".into()),
        ("PATH".into(), std::env::var("PATH").unwrap()),
    ];
    if as_agent {
        env.push(("OCTRYX_SESSION_TOKEN".into(), "test".into()));
    }
    let p = PtySession::spawn(SpawnSpec {
        program: env!("CARGO_BIN_EXE_octryx").into(),
        args: vec!["--data-dir".into(), path.clone(), "monitor".into()],
        cwd: dir.path().to_owned(),
        env,
        cols: 90,
        rows: 24,
        raw_log: None,
        ring_capacity: 65536,
    })
    .unwrap();
    see(&p, "Aurora");
    (p, state, dir)
}

fn see(p: &PtySession, text: &str) {
    assert!(
        p.wait_for_screen(Duration::from_secs(4), |s| (0..24)
            .any(|y| s.row_text(y).contains(text))),
        "missing {text}: {:?}",
        (0..24).map(|y| p.screen().row_text(y)).collect::<Vec<_>>()
    );
}
fn quit(p: &PtySession) {
    p.write(b"q").unwrap();
    assert!(p.wait_eof(Duration::from_secs(4)));
    assert_eq!(p.wait(), Some(0));
}

#[test]
fn mouse_approval_needs_a_separate_confirmation() {
    let (p, state, _dir) = start(Fake::default());
    p.write(b"\x1b[<0;10;4M").unwrap();
    see(&p, "cargo test");
    p.write(b"\x1b[<0;17;23M\x1b[<0;17;23M").unwrap();
    see(&p, "Sim, aprovar");
    assert!(state.lock().unwrap().decisions.is_empty());
    p.write(b"\x1b[<0;17;22M").unwrap();
    see(&p, "Fila livre");
    p.write(b"4").unwrap();
    see(&p, "Aprovado");
    quit(&p);
    assert_eq!(
        state.lock().unwrap().decisions,
        vec![json!({"approval_id":"apr-1","approve":true,"expected_late":false,"note":null})]
    );
}

#[test]
fn keyboard_denies_truncated_request() {
    let (p, state, _dir) = start(Fake {
        truncated: true,
        ..Fake::default()
    });
    p.write(b"\ra").unwrap();
    see(&p, "Só é possível negar");
    p.write(b"ns").unwrap();
    see(&p, "Negado");
    quit(&p);
    assert_eq!(state.lock().unwrap().decisions[0]["approve"], false);
}

#[test]
fn changed_command_cancels_decision() {
    invalidated(|f| f.changed = true);
}

#[test]
fn exited_session_cancels_decision() {
    invalidated(|f| f.exited = true);
}

#[test]
fn concurrent_decision_cancels_confirmation() {
    invalidated(|f| f.resolved = true);
}

fn invalidated(change: impl FnOnce(&mut Fake)) {
    let (p, state, _dir) = start(Fake::default());
    p.write(b"\ra").unwrap();
    see(&p, "Sim, aprovar");
    change(&mut state.lock().unwrap());
    p.write(b"s").unwrap();
    see(&p, "não confirmada");
    quit(&p);
    assert!(state.lock().unwrap().decisions.is_empty());
}

#[test]
fn terminal_detaches_back_to_team() {
    let (p, state, _dir) = start(Fake::default());
    p.write(b"2j\r").unwrap();
    see(&p, "Abrir terminal");
    p.write(b"t").unwrap();
    see(&p, "PTY-BOB");
    p.write(b"\x1dd").unwrap();
    see(&p, "De volta");
    quit(&p);
    assert!(state.lock().unwrap().detached);
}

#[test]
fn agent_cannot_use_decision_shortcuts() {
    let (p, state, _dir) = start(Fake {
        as_agent: true,
        ..Fake::default()
    });
    p.write(b"\ras").unwrap();
    see(&p, "reservadas ao operador");
    quit(&p);
    assert!(state.lock().unwrap().decisions.is_empty());
}

#[test]
fn scroll_to_review_then_ignore_pasted_keys() {
    let (p, state, _dir) = start(Fake {
        long: true,
        ..Fake::default()
    });
    p.write(b"\r").unwrap();
    see(&p, "Role até o fim");
    p.write(&b"\x1b[<65;10;4M".repeat(8)).unwrap();
    see(&p, "A Aprovar");
    p.write(b"\x1b[200~as\x1b[201~").unwrap();
    quit(&p);
    assert!(state.lock().unwrap().decisions.is_empty());
}

#[test]
fn paused_runs_do_not_require_history_on_each_refresh() {
    let dir = tempfile::tempdir_in("/tmp").unwrap();
    let listener = UnixListener::bind(dir.path().join("octryxd.sock")).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        for line in BufReader::new(stream.try_clone().unwrap()).lines() {
            let req: Value = serde_json::from_str(&line.unwrap()).unwrap();
            let result = match req["method"].as_str().unwrap() {
                "run.list" => {
                    json!([{"run_id":"paused","status":"PAUSED","workdir":"/tmp/Aurora","sessions":[],"lead_session_id":"bob"}])
                }
                "approval.list" => json!({"pending":[]}),
                method => panic!("unexpected RPC {method}"),
            };
            writeln!(
                stream,
                "{}",
                json!({"jsonrpc":"2.0","id":req["id"],"result":result})
            )
            .unwrap();
        }
    });
    let out = Command::new(env!("CARGO_BIN_EXE_octryx"))
        .arg("--data-dir")
        .arg(dir.path())
        .args(["monitor", "--once"])
        .output()
        .unwrap();
    assert!(out.status.success());
    server.join().unwrap();
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .contains("Aurora  PAUSED  paused  lead bob")
    );
}

#[test]
fn tabs_separate_pauses_and_confirm_batch_by_id() {
    let (p, state, _dir) = start(Fake {
        pauses: true,
        ..Fake::default()
    });
    p.write(b"2").unwrap();
    see(&p, "kiro");
    assert!(!(0..24).any(|i| p.screen().row_text(i).contains("Farol")));
    p.write(b"3").unwrap();
    see(&p, "Farol  ·  2");
    see(&p, "11/10/2026");
    p.write(b"\x1b[<0;5;5Mj e").unwrap();
    see(&p, "ENCERRAR · 2");
    assert!(state.lock().unwrap().ended.is_empty());
    p.write(b"s").unwrap();
    see(&p, "Nenhuma run pausada");
    p.write(b"4").unwrap();
    see(&p, "Encerrada  ·  Farol");
    quit(&p);
    assert_eq!(state.lock().unwrap().ended, ["p1", "p2"]);
}

#[test]
fn resume_only_after_confirmation() {
    let (p, state, _dir) = start(Fake {
        pauses: true,
        ..Fake::default()
    });
    p.write(b"3\rr").unwrap();
    see(&p, "Sim, retomar");
    assert!(state.lock().unwrap().resumed.is_empty());
    p.write(b"s").unwrap();
    see(&p, "Veja a aba Equipe");
    quit(&p);
    assert_eq!(state.lock().unwrap().resumed, ["p1"]);
}

#[test]
fn pause_resumed_elsewhere_is_never_ended() {
    let (p, state, _dir) = start(Fake {
        pauses: true,
        ..Fake::default()
    });
    p.write(b"3\re").unwrap();
    see(&p, "Sim, encerrar");
    state.lock().unwrap().resumed.push("p1".into());
    p.write(b"s").unwrap();
    see(&p, "sem confirmação");
    quit(&p);
    assert!(state.lock().unwrap().ended.is_empty());
}

//! Critérios de aceite da TASK-B3: cliente `attach` contra servidor falso, rodando dentro de um PTY.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use octryx_core::api::AttachFrame;
use octryx_pty::{PtySession, SpawnSpec};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

fn octryx_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_octryx"))
}

struct FakeAttach {
    dir: TempDir,
    frames: Arc<Mutex<Vec<AttachFrame>>>,
    params: Arc<Mutex<Option<Value>>>,
    handle: Option<JoinHandle<()>>,
}

enum Script {
    HelloThenWait,
    HelloThenExit(i32),
}

impl Drop for FakeAttach {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl FakeAttach {
    fn start(script: Script) -> Self {
        let dir = TempDir::new().unwrap();
        let sock = dir.path().join("octryxd.sock");
        let frames = Arc::new(Mutex::new(Vec::new()));
        let params = Arc::new(Mutex::new(None));
        let frames_bg = Arc::clone(&frames);
        let params_bg = Arc::clone(&params);
        let handle = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = UnixListener::bind(&sock).unwrap();
                let Ok(Ok((stream, _))) =
                    tokio::time::timeout(Duration::from_secs(8), listener.accept()).await
                else {
                    return;
                };
                let (reader, mut writer) = stream.into_split();
                let mut reader = BufReader::new(reader);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap() == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(req["method"], "session.attach");
                *params_bg.lock().unwrap() = Some(req["params"].clone());
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": req["id"],
                    "result": sample_session(),
                });
                let mut packed = serde_json::to_vec(&resp).unwrap();
                packed.push(b'\n');
                packed.extend(AttachFrame::Data(b"HELLO-FROM-SESSION".to_vec()).encode());
                if let Script::HelloThenExit(code) = script {
                    packed.extend(AttachFrame::Exit(Some(code)).encode());
                }
                writer.write_all(&packed).await.unwrap();
                writer.flush().await.unwrap();

                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let deadline = Instant::now() + Duration::from_secs(8);
                loop {
                    let remain = deadline.saturating_duration_since(Instant::now());
                    if remain.is_zero() {
                        break;
                    }
                    match tokio::time::timeout(remain, reader.read(&mut tmp)).await {
                        Ok(Ok(0)) | Err(_) => break,
                        Ok(Err(_)) => break,
                        Ok(Ok(n)) => {
                            buf.extend_from_slice(&tmp[..n]);
                            while let Ok(Some((frame, used))) = AttachFrame::decode(&buf) {
                                buf.drain(..used);
                                let done = matches!(frame, AttachFrame::Detach);
                                frames_bg.lock().unwrap().push(frame);
                                if done {
                                    return;
                                }
                            }
                        }
                    }
                }
            });
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let sock_path = dir.path().join("octryxd.sock");
        while !sock_path.exists() {
            assert!(
                Instant::now() < deadline,
                "servidor falso não criou o socket"
            );
            thread::sleep(Duration::from_millis(5));
        }
        Self {
            dir,
            frames,
            params,
            handle: Some(handle),
        }
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    fn wait_frames<F>(&self, timeout: Duration, pred: F) -> Vec<AttachFrame>
    where
        F: Fn(&[AttachFrame]) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            let snap = self.frames.lock().unwrap().clone();
            if pred(&snap) {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "timeout aguardando frames: {snap:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn sample_session() -> Value {
    json!({
        "session_id": "sess-1",
        "profile": "claude",
        "adapter": "claude-code",
        "role": "lead",
        "state": {"state": "idle"},
        "pid": 4242,
        "workdir": "/tmp/work",
        "task_id": null,
        "native_session_id": null,
        "started_at": "2026-11-20T15:00:00Z",
        "ended_at": null,
        "end_reason": null,
        "attached_clients": 1
    })
}

fn spawn_attach(data_dir: &Path) -> PtySession {
    let spec = SpawnSpec {
        program: octryx_bin().display().to_string(),
        args: vec![
            "--data-dir".to_string(),
            data_dir.display().to_string(),
            "attach".to_string(),
            "sess-1".to_string(),
        ],
        cwd: data_dir.to_path_buf(),
        env: vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_default(),
            ),
            ("TERM".to_string(), "xterm-256color".to_string()),
            (
                "HOME".to_string(),
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string()),
            ),
        ],
        cols: 80,
        rows: 24,
        raw_log: None,
        ring_capacity: 32 * 1024,
    };
    PtySession::spawn(spec).expect("spawn octryx attach no PTY")
}

fn data_concat(frames: &[AttachFrame]) -> Vec<u8> {
    let mut out = Vec::new();
    for frame in frames {
        if let AttachFrame::Data(bytes) = frame {
            out.extend_from_slice(bytes);
        }
    }
    out
}

#[test]
fn attach_in_pty_forwards_output_keyboard_and_detach() {
    let daemon = FakeAttach::start(Script::HelloThenWait);
    let session = spawn_attach(daemon.data_dir());
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| b
            .windows(b"HELLO-FROM-SESSION".len())
            .any(|w| w == b"HELLO-FROM-SESSION")),
        "tela não mostrou o Data do servidor; ring={:?}",
        String::from_utf8_lossy(&session.ring_snapshot())
    );

    let params = daemon.params.lock().unwrap().clone().expect("params");
    assert_eq!(params["session_id"], "sess-1");
    assert!(params["cols"].as_u64().unwrap() >= 1);
    assert!(params["rows"].as_u64().unwrap() >= 1);

    session.write(b"xyz").unwrap();
    daemon.wait_frames(Duration::from_secs(5), |frames| {
        data_concat(frames).windows(3).any(|w| w == b"xyz")
    });

    session.write(&[0x1d, 0x1d]).unwrap();
    daemon.wait_frames(Duration::from_secs(5), |frames| {
        data_concat(frames).contains(&0x1d)
    });

    session.write(&[0x1d, b'd']).unwrap();
    let frames = daemon.wait_frames(Duration::from_secs(5), |frames| {
        frames.iter().any(|f| matches!(f, AttachFrame::Detach))
    });
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, AttachFrame::Resize { .. })),
        "esperado Resize inicial: {frames:?}"
    );
    assert!(
        frames.iter().any(|f| matches!(f, AttachFrame::Focus)),
        "esperado Focus inicial: {frames:?}"
    );

    let code = session.wait();
    assert_eq!(code, Some(0), "detach deveria sair 0, code={code:?}");
}

#[test]
fn attach_in_pty_exits_with_session_code() {
    let daemon = FakeAttach::start(Script::HelloThenExit(7));
    let session = spawn_attach(daemon.data_dir());
    assert!(
        session.wait_for_ring(Duration::from_secs(5), |b| {
            let text = String::from_utf8_lossy(b);
            text.contains("HELLO-FROM-SESSION") && text.contains("código 7")
        }),
        "esperado HELLO e código 7 no ring; ring={:?}",
        String::from_utf8_lossy(&session.ring_snapshot())
    );
    assert_eq!(session.wait(), Some(7));
}

use std::fmt;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::json;

use crate::keys::encode_bracketed_paste;
use crate::script::{ScriptLine, Step, DEFAULT_TIMEOUT_MS};
use crate::session::{PtySession, SessionConfig, SessionError};
use crate::timeline::{TimelineKind, TimelineWriter};

#[derive(Debug, Clone)]
pub struct ProbeConfig {
    pub cols: u16,
    pub rows: u16,
    pub out_dir: PathBuf,
    pub command: String,
    pub args: Vec<String>,
    pub steps: Vec<ScriptLine>,
    pub cwd: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct ProbeSummary {
    pub out_dir: PathBuf,
    pub steps_executed: usize,
    pub exit_code: Option<u32>,
    pub snapshots: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum ProbeError {
    Io(io::Error),
    StepFailed {
        line_no: usize,
        raw: String,
        source: SessionError,
    },
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "erro de I/O no probe: {err}"),
            Self::StepFailed {
                line_no,
                raw,
                source,
            } => write!(f, "falha no passo da linha {line_no} ({raw}): {source}"),
        }
    }
}

impl std::error::Error for ProbeError {}

impl From<io::Error> for ProbeError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Executa um comando num PTY e roda todos os passos do roteiro gravando `raw.log`,
/// `timeline.jsonl` e snapshots em `config.out_dir`.
pub fn run_probe(config: ProbeConfig) -> Result<ProbeSummary, ProbeError> {
    fs::create_dir_all(&config.out_dir)?;

    let raw_log_path = config.out_dir.join("raw.log");
    let timeline_path = config.out_dir.join("timeline.jsonl");
    let timeline = Arc::new(TimelineWriter::create(&timeline_path)?);

    let mut session = PtySession::spawn(
        SessionConfig {
            command: config.command.clone(),
            args: config.args.clone(),
            cols: config.cols,
            rows: config.rows,
            scrollback: 2000,
            raw_log_path: Some(raw_log_path),
            cwd: config.cwd.clone(),
            on_output: None,
            on_eof: None,
        },
        Some(Arc::clone(&timeline)),
    )
    .map_err(|source| ProbeError::StepFailed {
        line_no: 0,
        raw: format!("spawn {}", config.command),
        source,
    })?;

    let mut snapshots = Vec::new();
    let mut exit_code: Option<u32> = None;

    let result: Result<usize, ProbeError> = if config.steps.is_empty() {
        let code =
            session
                .expect_exit(DEFAULT_TIMEOUT_MS)
                .map_err(|source| ProbeError::StepFailed {
                    line_no: 0,
                    raw: "expect_exit (sem roteiro)".to_string(),
                    source,
                })?;
        exit_code = Some(code);
        Ok(0)
    } else {
        let mut count = 0;
        for item in &config.steps {
            let _ = timeline.record(
                TimelineKind::Step,
                json!({
                    "phase": "start",
                    "line": item.line_no,
                    "step": item.raw,
                }),
            );

            let exec_res = execute_step(
                &session,
                &config.out_dir,
                &item.step,
                &mut snapshots,
                &mut exit_code,
            );
            match exec_res {
                Ok(()) => {
                    let _ = timeline.record(
                        TimelineKind::Step,
                        json!({
                            "phase": "ok",
                            "line": item.line_no,
                            "step": item.raw,
                        }),
                    );
                    count += 1;
                }
                Err(source) => {
                    let _ = timeline.record(
                        TimelineKind::Error,
                        json!({
                            "line": item.line_no,
                            "step": item.raw,
                            "error": source.to_string(),
                        }),
                    );
                    session.terminate();
                    return Err(ProbeError::StepFailed {
                        line_no: item.line_no,
                        raw: item.raw.clone(),
                        source,
                    });
                }
            }
        }
        Ok(count)
    };

    session.terminate();
    let steps_executed = result?;

    Ok(ProbeSummary {
        out_dir: config.out_dir,
        steps_executed,
        exit_code,
        snapshots,
    })
}

fn execute_step(
    session: &PtySession,
    out_dir: &std::path::Path,
    step: &Step,
    snapshots: &mut Vec<PathBuf>,
    exit_code: &mut Option<u32>,
) -> Result<(), SessionError> {
    match step {
        Step::Sleep { ms } => {
            thread::sleep(Duration::from_millis(*ms));
            Ok(())
        }
        Step::WaitIdle {
            idle_ms,
            timeout_ms,
        } => session.wait_idle(*idle_ms, *timeout_ms),
        Step::WaitText {
            regex, timeout_ms, ..
        } => session.wait_text(regex, *timeout_ms),
        Step::Send { text } => session.send_bytes(text.as_bytes()),
        Step::Paste { text } => {
            let payload = encode_bracketed_paste(text);
            session.send_bytes(&payload)
        }
        Step::Key { key } => session.send_bytes(&key.to_bytes()),
        Step::Snapshot { name } => {
            let path = out_dir.join(format!("{name}.txt"));
            let contents = session.screen_text();
            fs::write(&path, contents)?;
            snapshots.push(path);
            Ok(())
        }
        Step::Resize { cols, rows } => session.resize(*cols, *rows),
        Step::ExpectExit { timeout_ms } => {
            let code = session.expect_exit(*timeout_ms)?;
            *exit_code = Some(code);
            Ok(())
        }
    }
}

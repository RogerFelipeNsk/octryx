//! Formato JSONL de fixtures de sessão e reprodução num [`StateDetector`](crate::StateDetector).

use std::fs;
use std::path::Path;
use std::time::Duration;

use octryx_core::{OscSequence, ScreenView, StateChange};
use serde_json::Value;

use crate::detect::StateDetector;
use crate::error::AdapterError;
use crate::hook::parse_hook;

/// Reproduz um fixture JSONL e devolve as mudanças emitidas, na ordem.
///
/// Linhas vazias e linhas cujo primeiro caractere não branco é `#` são ignoradas.
/// A ordem de replay é a ordem das linhas; `t_ms` documenta o instante original.
pub fn replay(
    detector: &mut dyn StateDetector,
    fixture: &str,
) -> Result<Vec<StateChange>, AdapterError> {
    let mut changes = Vec::new();
    for (idx, line) in fixture.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let event: FixtureLine =
            serde_json::from_str(trimmed).map_err(|err| AdapterError::InvalidFixture {
                line: line_no,
                reason: err.to_string(),
            })?;
        let _ = event.t_ms;
        if let Some(change) = dispatch(detector, line_no, &event.kind, &event.data)? {
            changes.push(change);
        }
    }
    Ok(changes)
}

/// Lê um fixture do disco e chama [`replay`].
pub fn replay_path(
    detector: &mut dyn StateDetector,
    path: &Path,
) -> Result<Vec<StateChange>, AdapterError> {
    let text = fs::read_to_string(path)?;
    replay(detector, &text)
}

#[derive(Debug, serde::Deserialize)]
struct FixtureLine {
    t_ms: u64,
    kind: String,
    data: Value,
}

fn dispatch(
    detector: &mut dyn StateDetector,
    line: usize,
    kind: &str,
    data: &Value,
) -> Result<Option<StateChange>, AdapterError> {
    match kind {
        "output" => {
            let text = expect_string(data, line, "output")?;
            Ok(detector.on_output(text.as_bytes()))
        }
        "osc" => {
            let osc = parse_osc(data, line)?;
            Ok(detector.on_osc(&osc))
        }
        "hook" => {
            let event = parse_hook_data(data, line)?;
            Ok(detector.on_hook(&event))
        }
        "screen" => {
            let screen = parse_screen(data, line)?;
            Ok(detector.on_screen(&screen))
        }
        "silence" => {
            let ms = expect_ms(data, line)?;
            Ok(detector.on_silence(Duration::from_millis(ms)))
        }
        "exit" => Ok(detector.on_exit(parse_exit(data, line)?)),
        other => Err(AdapterError::InvalidFixture {
            line,
            reason: format!("kind desconhecido: {other}"),
        }),
    }
}

fn parse_osc(data: &Value, line: usize) -> Result<OscSequence, AdapterError> {
    let obj = expect_object(data, line, "osc")?;
    let code = obj
        .get("code")
        .and_then(Value::as_u64)
        .and_then(|code| u32::try_from(code).ok())
        .ok_or_else(|| invalid(line, "osc.code deve ser um inteiro"))?;
    let payload = obj
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(line, "osc.data deve ser string"))?;
    Ok(OscSequence {
        code,
        data: payload.to_string(),
    })
}

fn parse_hook_data(data: &Value, line: usize) -> Result<crate::hook::HookEvent, AdapterError> {
    let obj = expect_object(data, line, "hook")?;
    let harness = obj
        .get("harness")
        .and_then(Value::as_str)
        .unwrap_or("pty-generic");
    let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
    if let Some(stdin) = obj.get("stdin") {
        let stdin = stdin
            .as_str()
            .ok_or_else(|| invalid(line, "hook.stdin deve ser string"))?;
        return parse_hook(harness, name, stdin.as_bytes()).map_err(|err| match err {
            AdapterError::InvalidHook { reason, .. } => invalid(line, reason),
            other => other,
        });
    }
    if let Some(payload) = obj.get("payload") {
        let stdin = serde_json::to_string(payload).map_err(|err| invalid(line, err.to_string()))?;
        return parse_hook(harness, name, stdin.as_bytes()).map_err(|err| match err {
            AdapterError::InvalidHook { reason, .. } => invalid(line, reason),
            other => other,
        });
    }
    Err(invalid(line, "hook data precisa de stdin ou payload"))
}

fn parse_screen(data: &Value, line: usize) -> Result<TextScreen, AdapterError> {
    let (text, cursor, cols) = match data {
        Value::String(text) => (text.clone(), (0, 0), None),
        Value::Object(_) => {
            let obj = expect_object(data, line, "screen")?;
            let text = obj
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(line, "screen.text deve ser string"))?
                .to_string();
            let cursor = match obj.get("cursor") {
                None | Some(Value::Null) => (0, 0),
                Some(Value::Array(pair)) if pair.len() == 2 => {
                    let row = pair[0]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(|| invalid(line, "screen.cursor[0] inválido"))?;
                    let col = pair[1]
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .ok_or_else(|| invalid(line, "screen.cursor[1] inválido"))?;
                    (row, col)
                }
                _ => return Err(invalid(line, "screen.cursor deve ser [linha, coluna]")),
            };
            let cols = match obj.get("cols") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    value
                        .as_u64()
                        .and_then(|n| u16::try_from(n).ok())
                        .filter(|n| *n > 0)
                        .ok_or_else(|| invalid(line, "screen.cols inválido"))?,
                ),
            };
            (text, cursor, cols)
        }
        _ => return Err(invalid(line, "screen data deve ser string ou objeto")),
    };
    let rows: Vec<String> = if text.is_empty() {
        Vec::new()
    } else {
        text.lines().map(str::to_string).collect()
    };
    let width = cols.unwrap_or_else(|| {
        let longest = rows.iter().map(String::len).max().unwrap_or(0);
        u16::try_from(longest.max(1)).unwrap_or(u16::MAX)
    });
    Ok(TextScreen {
        rows,
        cols: width,
        cursor,
    })
}

fn expect_ms(data: &Value, line: usize) -> Result<u64, AdapterError> {
    match data {
        Value::Number(number) => number
            .as_u64()
            .ok_or_else(|| invalid(line, "silence deve ser um inteiro em ms")),
        Value::Object(obj) => obj
            .get("ms")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid(line, "silence.ms deve ser um inteiro")),
        _ => Err(invalid(line, "silence data deve ser número ou {\"ms\": n}")),
    }
}

fn parse_exit(data: &Value, line: usize) -> Result<Option<i32>, AdapterError> {
    match data {
        Value::Null => Ok(None),
        Value::Number(number) => {
            let code = number
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| invalid(line, "exit code fora do intervalo i32"))?;
            Ok(Some(code))
        }
        Value::Object(obj) => match obj.get("code") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Number(number)) => {
                let code = number
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or_else(|| invalid(line, "exit.code fora do intervalo i32"))?;
                Ok(Some(code))
            }
            _ => Err(invalid(line, "exit.code deve ser inteiro ou null")),
        },
        _ => Err(invalid(
            line,
            "exit data deve ser número, null ou {\"code\": n}",
        )),
    }
}

fn expect_string(data: &Value, line: usize, what: &str) -> Result<String, AdapterError> {
    data.as_str()
        .map(str::to_string)
        .ok_or_else(|| invalid(line, format!("{what} data deve ser string")))
}

fn expect_object<'a>(
    data: &'a Value,
    line: usize,
    what: &str,
) -> Result<&'a serde_json::Map<String, Value>, AdapterError> {
    data.as_object()
        .ok_or_else(|| invalid(line, format!("{what} data deve ser objeto")))
}

fn invalid(line: usize, reason: impl Into<String>) -> AdapterError {
    AdapterError::InvalidFixture {
        line,
        reason: reason.into(),
    }
}

struct TextScreen {
    rows: Vec<String>,
    cols: u16,
    cursor: (u16, u16),
}

impl ScreenView for TextScreen {
    fn size(&self) -> (u16, u16) {
        let rows = u16::try_from(self.rows.len()).unwrap_or(u16::MAX);
        (self.cols, rows)
    }

    fn row_text(&self, row: u16) -> String {
        self.rows
            .get(usize::from(row))
            .map(|line| line.trim_end().to_string())
            .unwrap_or_default()
    }

    fn cursor(&self) -> (u16, u16) {
        self.cursor
    }
}

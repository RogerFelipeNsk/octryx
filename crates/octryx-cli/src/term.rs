//! Tamanho do terminal do cliente, para `session.spawn` e `attach`.

use std::io::{self, IsTerminal};
use std::process::{Command, Stdio};

const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;

/// Colunas e linhas do stdout, ou 80×24 se não for um TTY.
#[must_use]
pub fn size() -> (u16, u16) {
    if !io::stdout().is_terminal() {
        return (DEFAULT_COLS, DEFAULT_ROWS);
    }
    from_env()
        .or_else(from_stty)
        .unwrap_or((DEFAULT_COLS, DEFAULT_ROWS))
}

fn from_env() -> Option<(u16, u16)> {
    let cols = std::env::var("COLUMNS").ok()?.parse().ok()?;
    let rows = std::env::var("LINES").ok()?.parse().ok()?;
    (cols > 0 && rows > 0).then_some((cols, rows))
}

fn from_stty() -> Option<(u16, u16)> {
    let output = Command::new("stty")
        .arg("size")
        .stdin(Stdio::inherit())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    let rows = parts.next()?.parse().ok()?;
    let cols = parts.next()?.parse().ok()?;
    (cols > 0 && rows > 0).then_some((cols, rows))
}

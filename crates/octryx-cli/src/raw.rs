//! Modo raw do terminal via wrappers seguros de `nix::sys::termios` (sem `unsafe` nesta crate).

use std::io::{self, IsTerminal, Write};

use nix::sys::termios::{self, SetArg, Termios};

const ALT_SCREEN_ON: &[u8] = b"\x1b[?1049h\x1b[?25h";
const ALT_SCREEN_OFF: &[u8] = b"\x1b[?1049l\x1b[?25h\x1b[0m";

/// Entra em modo raw + tela alternativa e restaura no `Drop` (erro, `SIGTERM`, pânico).
pub struct RawGuard {
    original: Option<Termios>,
    restored: bool,
}

impl RawGuard {
    /// Se stdin não for TTY, devolve um guarda inerte.
    #[must_use]
    pub fn enter() -> Self {
        let stdin = io::stdin();
        if !stdin.is_terminal() {
            return Self {
                original: None,
                restored: true,
            };
        }
        let Ok(original) = termios::tcgetattr(&stdin) else {
            return Self {
                original: None,
                restored: true,
            };
        };
        let mut raw = original.clone();
        termios::cfmakeraw(&mut raw);
        if termios::tcsetattr(&stdin, SetArg::TCSANOW, &raw).is_err() {
            return Self {
                original: None,
                restored: true,
            };
        }
        let _ = write_bytes(ALT_SCREEN_ON);
        Self {
            original: Some(original),
            restored: false,
        }
    }

    pub fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let _ = write_bytes(ALT_SCREEN_OFF);
        if let Some(ref original) = self.original {
            let stdin = io::stdin();
            let _ = termios::tcsetattr(&stdin, SetArg::TCSAFLUSH, original);
        }
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn write_bytes(bytes: &[u8]) -> io::Result<()> {
    let mut out = io::stdout();
    out.write_all(bytes)?;
    out.flush()
}

//! Modo raw do terminal via wrappers seguros de `nix::sys::termios` (sem `unsafe` nesta crate).

use std::io::{self, IsTerminal, Write};

use nix::sys::termios::{self, SetArg, Termios};

const ALT_SCREEN_ON: &[u8] = b"\x1b[?1049h\x1b[?25h";
/// Desfaz também os modos que o harness pode ter ligado e não desligou ao morrer: rastreio de
/// mouse (1000/1002/1003, SGR 1006, urxvt 1015), foco (1004), colagem entre colchetes (2004),
/// teclas de cursor da aplicação (1), teclado do kitty e `modifyOtherKeys`.
const ALT_SCREEN_OFF: &[u8] = b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?1015l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b>\x1b[<u\x1b[>4;0m\x1b[?1049l\x1b[?25h\x1b[0m";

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

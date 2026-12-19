//! Emulador de terminal `vt100` e implementação de [`octryx_core::ScreenView`].

use std::num::NonZeroU16;

use octryx_core::ScreenView;

use crate::error::PtyError;

const DEFAULT_SCROLLBACK: usize = 2000;

/// Sequência emitida antes de `state_formatted()` para limpar modos residuais do terminal destino.
const CLEAN_REDRAW_PREFIX: &[u8] =
    b"\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[2J\x1b[H";

/// Snapshot imutável da tela do emulador que implementa [`octryx_core::ScreenView`].
#[derive(Debug, Clone)]
pub struct ScreenSnapshot {
    screen: vt100::Screen,
}

impl ScreenSnapshot {
    /// Cria um snapshot a partir de uma tela `vt100`.
    #[must_use]
    pub fn from_vt100(screen: vt100::Screen) -> Self {
        Self { screen }
    }

    /// Gera os bytes ANSI completos para redesenhar esta tela em um terminal limpo.
    #[must_use]
    pub fn redraw_bytes(&self) -> Vec<u8> {
        let formatted = self.screen.state_formatted();
        let mut out = Vec::with_capacity(CLEAN_REDRAW_PREFIX.len() + formatted.len());
        out.extend_from_slice(CLEAN_REDRAW_PREFIX);
        out.extend_from_slice(formatted.as_bytes());
        out
    }
}

impl ScreenView for ScreenSnapshot {
    fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.screen.size();
        (cols.get(), rows.get())
    }

    fn row_text(&self, row: u16) -> String {
        let (cols, rows) = self.size();
        if row >= rows {
            return String::new();
        }
        self.screen
            .rows(0, cols)
            .nth(usize::from(row))
            .map(|line| line.trim_end().to_string())
            .unwrap_or_default()
    }

    fn cursor(&self) -> (u16, u16) {
        self.screen.cursor_position()
    }
}

/// Emulador de terminal em memória baseado em `vt100`.
pub struct TerminalEmulator {
    parser: vt100::Parser,
}

impl TerminalEmulator {
    /// Cria um novo emulador com tamanho `(cols, rows)` e scrollback padrão.
    pub fn new(cols: u16, rows: u16) -> Result<Self, PtyError> {
        Self::with_scrollback(cols, rows, DEFAULT_SCROLLBACK)
    }

    /// Cria um novo emulador com tamanho `(cols, rows)` e capacidade de scrollback explícita.
    pub fn with_scrollback(cols: u16, rows: u16, scrollback: usize) -> Result<Self, PtyError> {
        let (cols_nz, rows_nz) = validate_nonzero_size(cols, rows)?;
        Ok(Self {
            parser: vt100::Parser::new(rows_nz, cols_nz, scrollback),
        })
    }

    /// Alimenta o emulador com bytes crus vindos do PTY.
    pub fn process(&mut self, bytes: &[u8]) {
        self.parser.process(bytes);
    }

    /// Redimensiona o emulador para `(cols, rows)`.
    pub fn resize(&mut self, cols: u16, rows: u16) -> Result<(), PtyError> {
        let (cols_nz, rows_nz) = validate_nonzero_size(cols, rows)?;
        self.parser.set_size(rows_nz, cols_nz);
        Ok(())
    }

    /// Posição atual do cursor em `(linha, coluna)` (base 0).
    #[must_use]
    pub fn cursor(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    /// Retorna um snapshot imutável da tela atual.
    #[must_use]
    pub fn screen(&self) -> ScreenSnapshot {
        ScreenSnapshot::from_vt100(self.parser.screen().clone())
    }

    /// Retorna bytes ANSI para redesenhar a tela atual em um terminal limpo.
    #[must_use]
    pub fn redraw_bytes(&self) -> Vec<u8> {
        self.screen().redraw_bytes()
    }
}

fn validate_nonzero_size(cols: u16, rows: u16) -> Result<(NonZeroU16, NonZeroU16), PtyError> {
    let cols_nz = NonZeroU16::new(cols).ok_or(PtyError::InvalidSize { cols, rows })?;
    let rows_nz = NonZeroU16::new(rows).ok_or(PtyError::InvalidSize { cols, rows })?;
    Ok((cols_nz, rows_nz))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_view_tracks_clear_and_cursor_movement() {
        let mut emu = TerminalEmulator::new(40, 10).unwrap();
        emu.process(b"lixo antigo\r\nlinha dois");
        emu.process(b"\x1b[2J\x1b[3;5HOla Octryx");

        let snap = emu.screen();
        assert_eq!(snap.size(), (40, 10));
        assert_eq!(snap.row_text(0), "");
        assert_eq!(snap.row_text(2), "    Ola Octryx");
        assert_eq!(snap.cursor(), (2, 14));
        assert!(snap.text().contains("    Ola Octryx"));
        assert!(!snap.text().contains("lixo antigo"));
    }

    #[test]
    fn redraw_bytes_reproduces_identical_screen_text_and_cursor() {
        let mut emu1 = TerminalEmulator::new(50, 12).unwrap();
        emu1.process(b"\x1b[2;3H\x1b[32mTitulo\x1b[0m\x1b[5;10HConteudo\x1b[6;4H");

        let redraw = emu1.redraw_bytes();

        let mut emu2 = TerminalEmulator::new(50, 12).unwrap();
        emu2.process(b"sujeira previa\x1b[?1000h");
        emu2.process(&redraw);

        assert_eq!(emu2.screen().text(), emu1.screen().text());
        assert_eq!(emu2.screen().cursor(), emu1.screen().cursor());
    }
}

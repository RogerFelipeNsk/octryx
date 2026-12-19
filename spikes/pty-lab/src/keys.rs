use std::fmt;

/// Teclas suportadas para injeção no PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Enter,
    Esc,
    Tab,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    /// Controle com caractere ASCII (`a`..`z`, `]`, `\`, etc.).
    Ctrl(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyParseError {
    pub input: String,
}

impl fmt::Display for KeyParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tecla inválida '{}'; valores aceitos: Enter, Esc, Tab, Backspace, Up, Down, Left, Right, C-a..C-z, C-], C-\\",
            self.input
        )
    }
}

impl std::error::Error for KeyParseError {}

/// Faz o parse do nome de uma tecla.
pub fn parse_key(name: &str) -> Result<Key, KeyParseError> {
    let trimmed = name.trim();
    match trimmed {
        "Enter" => Ok(Key::Enter),
        "Esc" => Ok(Key::Esc),
        "Tab" => Ok(Key::Tab),
        "Backspace" => Ok(Key::Backspace),
        "Up" => Ok(Key::Up),
        "Down" => Ok(Key::Down),
        "Left" => Ok(Key::Left),
        "Right" => Ok(Key::Right),
        _ => {
            if let Some(rest) = trimmed.strip_prefix("C-") {
                let mut chars = rest.chars();
                if let (Some(ch), None) = (chars.next(), chars.next()) {
                    let lower = ch.to_ascii_lowercase();
                    if lower.is_ascii_lowercase() {
                        let code = (lower as u8) - b'a' + 1;
                        return Ok(Key::Ctrl(code));
                    }
                    if ch == ']' {
                        return Ok(Key::Ctrl(0x1d));
                    }
                    if ch == '\\' {
                        return Ok(Key::Ctrl(0x1c));
                    }
                }
            }
            Err(KeyParseError {
                input: trimmed.to_string(),
            })
        }
    }
}

impl Key {
    /// Codifica a tecla nos bytes ANSI enviados ao PTY.
    #[must_use]
    pub fn to_bytes(self) -> Vec<u8> {
        match self {
            Self::Enter => vec![b'\r'],
            Self::Esc => vec![0x1b],
            Self::Tab => vec![b'\t'],
            Self::Backspace => vec![0x7f],
            Self::Up => b"\x1b[A".to_vec(),
            Self::Down => b"\x1b[B".to_vec(),
            Self::Left => b"\x1b[D".to_vec(),
            Self::Right => b"\x1b[C".to_vec(),
            Self::Ctrl(byte) => vec![byte],
        }
    }
}

/// Envolve um texto com sequências de bracketed paste (`ESC[200~ ... ESC[201~`).
#[must_use]
pub fn encode_bracketed_paste(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 12);
    out.extend_from_slice(b"\x1b[200~");
    out.extend_from_slice(text.as_bytes());
    out.extend_from_slice(b"\x1b[201~");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_required_keys() {
        assert_eq!(parse_key("Enter").unwrap().to_bytes(), b"\r");
        assert_eq!(parse_key("Esc").unwrap().to_bytes(), &[0x1b]);
        assert_eq!(parse_key("Tab").unwrap().to_bytes(), b"\t");
        assert_eq!(parse_key("Backspace").unwrap().to_bytes(), &[0x7f]);
        assert_eq!(parse_key("Up").unwrap().to_bytes(), b"\x1b[A");
        assert_eq!(parse_key("Down").unwrap().to_bytes(), b"\x1b[B");
        assert_eq!(parse_key("Left").unwrap().to_bytes(), b"\x1b[D");
        assert_eq!(parse_key("Right").unwrap().to_bytes(), b"\x1b[C");
    }

    #[test]
    fn encodes_ctrl_keys() {
        assert_eq!(parse_key("C-a").unwrap().to_bytes(), &[0x01]);
        assert_eq!(parse_key("C-c").unwrap().to_bytes(), &[0x03]);
        assert_eq!(parse_key("C-o").unwrap().to_bytes(), &[0x0f]);
        assert_eq!(parse_key("C-z").unwrap().to_bytes(), &[0x1a]);
        assert_eq!(parse_key("C-]").unwrap().to_bytes(), &[0x1d]);
        assert_eq!(parse_key("C-\\").unwrap().to_bytes(), &[0x1c]);
    }

    #[test]
    fn rejects_invalid_keys() {
        assert!(parse_key("C-1").is_err());
        assert!(parse_key("C-ab").is_err());
        assert!(parse_key("F1").is_err());
        assert!(parse_key("").is_err());
    }

    #[test]
    fn encodes_bracketed_paste_bytes() {
        assert_eq!(
            encode_bracketed_paste("linha1\nlinha2"),
            b"\x1b[200~linha1\nlinha2\x1b[201~"
        );
    }
}

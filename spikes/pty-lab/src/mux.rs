use std::fmt::Write as _;

/// Estado da máquina de entrada do `mini-mux`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefixMode {
    Passthrough,
    AwaitCommand,
    OverlayList,
}

/// Ações produzidas pela máquina de estados do prefixo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxAction {
    /// Encaminha bytes brutos para a sessão visível.
    ForwardBytes(Vec<u8>),
    /// Alterna para a sessão de índice 0-based.
    SwitchSession(usize),
    /// Abre o overlay de lista de sessões.
    ShowListOverlay,
    /// Fecha o overlay e redesenha a sessão ativa.
    HideOverlay,
    /// Encerra todas as sessões e sai.
    Quit,
    /// Tecla ignorada (ex.: tecla inválida após o prefixo).
    Noop,
}

/// Máquina de estados determinística para interceptação da tecla de prefixo.
#[derive(Debug, Clone)]
pub struct PrefixStateMachine {
    prefix_byte: u8,
    mode: PrefixMode,
}

impl PrefixStateMachine {
    #[must_use]
    pub fn new(prefix_byte: u8) -> Self {
        Self {
            prefix_byte,
            mode: PrefixMode::Passthrough,
        }
    }

    #[must_use]
    pub fn mode(&self) -> PrefixMode {
        self.mode
    }

    #[must_use]
    pub fn prefix_byte(&self) -> u8 {
        self.prefix_byte
    }

    /// Processa um bloco de bytes lidos do terminal do usuário e retorna as ações resultantes.
    pub fn handle_bytes(&mut self, input: &[u8]) -> Vec<MuxAction> {
        let mut actions = Vec::new();
        let mut forward_buf = Vec::new();

        for &byte in input {
            match self.mode {
                PrefixMode::Passthrough => {
                    if byte == self.prefix_byte {
                        if !forward_buf.is_empty() {
                            actions.push(MuxAction::ForwardBytes(std::mem::take(&mut forward_buf)));
                        }
                        self.mode = PrefixMode::AwaitCommand;
                    } else {
                        forward_buf.push(byte);
                    }
                }
                PrefixMode::AwaitCommand => match byte {
                    b if b == self.prefix_byte => {
                        self.mode = PrefixMode::Passthrough;
                        forward_buf.push(self.prefix_byte);
                    }
                    b'1'..=b'9' => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::SwitchSession((byte - b'1') as usize));
                    }
                    b'l' | b'L' => {
                        self.mode = PrefixMode::OverlayList;
                        actions.push(MuxAction::ShowListOverlay);
                    }
                    b'q' | b'Q' => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::Quit);
                    }
                    _ => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::Noop);
                    }
                },
                PrefixMode::OverlayList => match byte {
                    b'1'..=b'9' => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::SwitchSession((byte - b'1') as usize));
                    }
                    b'q' | b'Q' => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::Quit);
                    }
                    0x1b | b'l' | b'L' | b'\r' | b'\n' | b' ' => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::HideOverlay);
                    }
                    b if b == self.prefix_byte => {
                        self.mode = PrefixMode::Passthrough;
                        actions.push(MuxAction::HideOverlay);
                    }
                    _ => {
                        actions.push(MuxAction::Noop);
                    }
                },
            }
        }

        if !forward_buf.is_empty() {
            actions.push(MuxAction::ForwardBytes(forward_buf));
        }

        actions
    }
}

/// Informações resumidas de uma sessão para exibição no overlay `<prefix> l`.
#[derive(Debug, Clone)]
pub struct SessionStatusInfo {
    pub index_1based: usize,
    pub label: String,
    pub active: bool,
    pub running: bool,
    pub exit_code: Option<u32>,
}

/// Desenha o overlay de lista de sessões centralizado sobre a tela atual.
#[must_use]
pub fn render_session_list_overlay(
    sessions: &[SessionStatusInfo],
    prefix_label: &str,
    cols: u16,
    rows: u16,
) -> String {
    let mut lines = Vec::new();
    lines.push(format!(" Octryx mini-mux  (prefixo: {prefix_label}) "));
    lines.push(String::new());
    for s in sessions {
        let marker = if s.active { '*' } else { ' ' };
        let state = if s.running {
            "rodando".to_string()
        } else if let Some(code) = s.exit_code {
            format!("encerrada (exit {code})")
        } else {
            "encerrada".to_string()
        };
        lines.push(format!(
            " {marker} [{}] {:<28}  {}",
            s.index_1based,
            truncate_chars(&s.label, 28),
            state
        ));
    }
    lines.push(String::new());
    lines.push(" [1-9] alternar  [l/Esc] fechar  [q] encerrar tudo ".to_string());

    let max_content = lines
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(40)
        .min(cols.saturating_sub(4) as usize)
        .max(20);
    let box_width = max_content + 2;
    let box_height = lines.len() + 2;

    let start_col = (cols as usize).saturating_sub(box_width) / 2 + 1;
    let start_row = (rows as usize).saturating_sub(box_height) / 2 + 1;

    let mut out = String::new();
    // Oculta cursor e posiciona borda superior
    out.push_str("\x1b[?25l\x1b[0m\x1b[38;5;255;48;5;236m");
    let _ = write!(
        out,
        "\x1b[{};{}H+{}+",
        start_row,
        start_col,
        "-".repeat(max_content)
    );
    for (i, line) in lines.iter().enumerate() {
        let clipped = truncate_chars(line, max_content);
        let pad = max_content.saturating_sub(clipped.chars().count());
        let _ = write!(
            out,
            "\x1b[{};{}H|{}{}|",
            start_row + 1 + i,
            start_col,
            clipped,
            " ".repeat(pad)
        );
    }
    let _ = write!(
        out,
        "\x1b[{};{}H+{}+\x1b[0m",
        start_row + 1 + lines.len(),
        start_col,
        "-".repeat(max_content)
    );
    out
}

/// Divide a lista de argumentos após `--` usando `:::` como separador de comandos.
pub fn split_commands(args: &[String]) -> Result<Vec<Vec<String>>, String> {
    let mut commands = Vec::new();
    let mut current = Vec::new();

    for arg in args {
        if arg == ":::" {
            if current.is_empty() {
                return Err("comando vazio antes de ':::'".to_string());
            }
            commands.push(std::mem::take(&mut current));
        } else {
            current.push(arg.clone());
        }
    }

    if current.is_empty() {
        return Err("comando vazio após ':::' ou nenhum comando informado".to_string());
    }
    commands.push(current);
    Ok(commands)
}

fn truncate_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        s.to_string()
    } else if max > 3 {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    } else {
        s.chars().take(max).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_normal_bytes_in_passthrough() {
        let mut sm = PrefixStateMachine::new(0x0f);
        assert_eq!(
            sm.handle_bytes(b"hello\r"),
            vec![MuxAction::ForwardBytes(b"hello\r".to_vec())]
        );
        assert_eq!(sm.mode(), PrefixMode::Passthrough);
    }

    #[test]
    fn prefix_followed_by_prefix_sends_literal_prefix() {
        let mut sm = PrefixStateMachine::new(0x0f);
        assert_eq!(sm.handle_bytes(&[0x0f]), vec![]);
        assert_eq!(sm.mode(), PrefixMode::AwaitCommand);
        assert_eq!(
            sm.handle_bytes(&[0x0f]),
            vec![MuxAction::ForwardBytes(vec![0x0f])]
        );
        assert_eq!(sm.mode(), PrefixMode::Passthrough);
    }

    #[test]
    fn prefix_switches_sessions_and_quits() {
        let mut sm = PrefixStateMachine::new(0x1d); // C-]
        assert_eq!(
            sm.handle_bytes(b"\x1d1\x1d2\x1d9"),
            vec![
                MuxAction::SwitchSession(0),
                MuxAction::SwitchSession(1),
                MuxAction::SwitchSession(8),
            ]
        );
        assert_eq!(sm.handle_bytes(b"\x1dq"), vec![MuxAction::Quit]);
        assert_eq!(sm.mode(), PrefixMode::Passthrough);
    }

    #[test]
    fn prefix_invalid_key_returns_to_passthrough_without_forwarding() {
        let mut sm = PrefixStateMachine::new(0x0f);
        assert_eq!(
            sm.handle_bytes(b"ab\x0fzcd"),
            vec![
                MuxAction::ForwardBytes(b"ab".to_vec()),
                MuxAction::Noop,
                MuxAction::ForwardBytes(b"cd".to_vec()),
            ]
        );
        assert_eq!(sm.mode(), PrefixMode::Passthrough);
    }

    #[test]
    fn overlay_list_blocks_passthrough_until_closed_or_switched() {
        let mut sm = PrefixStateMachine::new(0x0f);
        assert_eq!(sm.handle_bytes(b"\x0fl"), vec![MuxAction::ShowListOverlay]);
        assert_eq!(sm.mode(), PrefixMode::OverlayList);
        // Teclas aleatórias não vazam para a sessão enquanto o overlay está aberto
        assert_eq!(sm.handle_bytes(b"x"), vec![MuxAction::Noop]);
        assert_eq!(sm.mode(), PrefixMode::OverlayList);
        // Esc fecha e volta a passthrough
        assert_eq!(sm.handle_bytes(&[0x1b]), vec![MuxAction::HideOverlay]);
        assert_eq!(sm.mode(), PrefixMode::Passthrough);
        // Número no overlay alterna direto para a sessão
        assert_eq!(
            sm.handle_bytes(b"\x0fl2"),
            vec![MuxAction::ShowListOverlay, MuxAction::SwitchSession(1)]
        );
        assert_eq!(sm.mode(), PrefixMode::Passthrough);
    }

    #[test]
    fn splits_commands_on_triple_colon() {
        let args: Vec<String> = ["claude", "--tools", "", ":::", "codex", "-s", "read-only"]
            .into_iter()
            .map(String::from)
            .collect();
        let parsed = split_commands(&args).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], vec!["claude", "--tools", ""]);
        assert_eq!(parsed[1], vec!["codex", "-s", "read-only"]);

        let bad: Vec<String> = ["claude", ":::"].into_iter().map(String::from).collect();
        assert!(split_commands(&bad).is_err());
    }
}

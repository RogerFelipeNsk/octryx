//! Máquina de estados da tecla de prefixo (G9 / D15).

/// Ações produzidas pela máquina ao consumir bytes do teclado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrefixAction {
    /// Encaminha bytes brutos à sessão visível (`AttachFrame::Data`).
    Forward(Vec<u8>),
    /// `Ctrl-] d`: desconecta sem encerrar a sessão.
    Detach,
    /// `Ctrl-] 0`: volta ao lead (usado pelo launcher, TASK-B4).
    SwitchLead,
    /// `Ctrl-] 1`…`9`: mostra a sessão N (1-based).
    SwitchSlot(u8),
    /// `Ctrl-] l`: lista sessões.
    ShowList,
    /// Fecha o overlay da lista (Esc, `l`, Enter, espaço ou o prefixo de novo).
    HideOverlay,
    /// `Ctrl-] p`: pausa a run (launcher).
    PauseRun,
    /// Solicita login no Claude pelo terminal humano, sem enviar bytes ao agente.
    RenewClaude,
    /// `Ctrl-] a`: mostra o pedido de aprovação mais antigo.
    ShowApproval,
    /// Resposta `y`/`n` no overlay de aprovação.
    DecideApproval(bool),
    /// `Ctrl-] e`: mostra os últimos eventos da run.
    ShowEvents,
    /// `Ctrl-] t`: lista sessões para take over (ou volta ao lead).
    ShowTakeover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Passthrough,
    AwaitCommand,
    OverlayList,
    OverlayApproval,
    OverlayEvents,
    OverlayTakeover,
}

/// Intercepta a tecla de prefixo e devolve ações determinísticas.
#[derive(Debug, Clone)]
pub struct PrefixMachine {
    prefix_byte: u8,
    mode: Mode,
}

impl PrefixMachine {
    #[must_use]
    pub fn new(prefix_byte: u8) -> Self {
        Self {
            prefix_byte,
            mode: Mode::Passthrough,
        }
    }

    /// Volta ao passthrough (ex.: take over devolve o lead sem esperar o overlay).
    pub(crate) fn reset(&mut self) {
        self.mode = Mode::Passthrough;
    }

    /// Interpreta um bloco de bytes lidos do terminal (codificação do teclado).
    pub fn handle_bytes(&mut self, input: &[u8]) -> Vec<PrefixAction> {
        let mut actions = Vec::new();
        let mut forward = Vec::new();

        for &byte in input {
            match self.mode {
                Mode::Passthrough => {
                    if byte == self.prefix_byte {
                        if !forward.is_empty() {
                            actions.push(PrefixAction::Forward(std::mem::take(&mut forward)));
                        }
                        self.mode = Mode::AwaitCommand;
                    } else {
                        forward.push(byte);
                    }
                }
                Mode::AwaitCommand => {
                    if byte == self.prefix_byte {
                        self.mode = Mode::Passthrough;
                        forward.push(self.prefix_byte);
                    } else if byte == b'd' || byte == b'D' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::Detach);
                    } else if byte == b'0' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::SwitchLead);
                    } else if (b'1'..=b'9').contains(&byte) {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::SwitchSlot(byte - b'0'));
                    } else if byte == b'l' || byte == b'L' {
                        self.mode = Mode::OverlayList;
                        actions.push(PrefixAction::ShowList);
                    } else if byte == b'r' || byte == b'R' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::RenewClaude);
                    } else if byte == b'p' || byte == b'P' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::PauseRun);
                    } else if byte == b'a' || byte == b'A' {
                        self.mode = Mode::OverlayApproval;
                        actions.push(PrefixAction::ShowApproval);
                    } else if byte == b'e' || byte == b'E' {
                        self.mode = Mode::OverlayEvents;
                        actions.push(PrefixAction::ShowEvents);
                    } else if byte == b't' || byte == b'T' {
                        self.mode = Mode::OverlayTakeover;
                        actions.push(PrefixAction::ShowTakeover);
                    } else {
                        self.mode = Mode::Passthrough;
                    }
                }
                Mode::OverlayList => {
                    if byte == b'0' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::SwitchLead);
                    } else if (b'1'..=b'9').contains(&byte) {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::SwitchSlot(byte - b'0'));
                    } else if byte == b'd' || byte == b'D' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::Detach);
                    } else if byte == self.prefix_byte
                        || byte == 0x1b
                        || byte == b'l'
                        || byte == b'L'
                        || byte == b'\r'
                        || byte == b'\n'
                        || byte == b' '
                    {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::HideOverlay);
                    }
                }
                Mode::OverlayApproval => {
                    if byte == b'y' || byte == b'Y' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::DecideApproval(true));
                    } else if byte == b'n' || byte == b'N' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::DecideApproval(false));
                    } else {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::HideOverlay);
                    }
                }
                Mode::OverlayEvents => {
                    self.mode = Mode::Passthrough;
                    actions.push(PrefixAction::HideOverlay);
                }
                Mode::OverlayTakeover => {
                    if byte == b'0' {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::SwitchLead);
                    } else if (b'1'..=b'9').contains(&byte) {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::SwitchSlot(byte - b'0'));
                    } else {
                        self.mode = Mode::Passthrough;
                        actions.push(PrefixAction::HideOverlay);
                    }
                }
            }
        }

        if !forward.is_empty() {
            actions.push(PrefixAction::Forward(forward));
        }
        actions
    }
}

/// Converte `[ui] prefix_key` (`C-]`, `C-o`, …) no byte correspondente.
#[must_use]
pub fn parse_prefix_key(name: &str) -> Option<u8> {
    let rest = name.trim().strip_prefix("C-")?;
    let mut chars = rest.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    match ch {
        ']' => Some(0x1d),
        '\\' => Some(0x1c),
        c if c.is_ascii_alphabetic() => Some(c.to_ascii_lowercase() as u8 - b'a' + 1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_prefix_key_ctrl_bracket_and_letters() {
        assert_eq!(parse_prefix_key("C-]"), Some(0x1d));
        assert_eq!(parse_prefix_key("C-o"), Some(0x0f));
        assert_eq!(parse_prefix_key("C-\\"), Some(0x1c));
        assert!(parse_prefix_key("Enter").is_none());
        assert!(parse_prefix_key("C-ab").is_none());
    }

    #[test]
    fn passthrough_forwards_plain_keyboard_bytes() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(b"abc"),
            vec![PrefixAction::Forward(b"abc".to_vec())]
        );
    }

    #[test]
    fn prefix_then_d_detaches() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(sm.handle_bytes(&[0x1d, b'd']), vec![PrefixAction::Detach]);
        assert_eq!(sm.handle_bytes(&[0x1d, b'D']), vec![PrefixAction::Detach]);
    }

    #[test]
    fn doubled_prefix_forwards_the_prefix_byte() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[0x1d, 0x1d]),
            vec![PrefixAction::Forward(vec![0x1d])]
        );
    }

    #[test]
    fn prefix_split_across_reads_still_detaches() {
        let mut sm = PrefixMachine::new(0x1d);
        assert!(sm.handle_bytes(&[0x1d]).is_empty());
        assert_eq!(sm.handle_bytes(b"d"), vec![PrefixAction::Detach]);
    }

    #[test]
    fn mixed_forward_and_literal_prefix() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[b'a', b'b', 0x1d, 0x1d, b'c']),
            vec![
                PrefixAction::Forward(b"ab".to_vec()),
                PrefixAction::Forward(vec![0x1d, b'c']),
            ]
        );
    }

    #[test]
    fn renew_login_is_a_local_keyboard_action() {
        let mut sm = PrefixMachine::new(0x1d);
        assert!(sm.handle_bytes(&[0x1d]).is_empty());
        assert_eq!(sm.handle_bytes(b"r"), [PrefixAction::RenewClaude]);
        assert_eq!(sm.handle_bytes(b"r"), [PrefixAction::Forward(vec![b'r'])]);
    }

    #[test]
    fn unknown_after_prefix_is_swallowed() {
        let mut sm = PrefixMachine::new(0x1d);
        assert!(sm.handle_bytes(&[0x1d, b'x']).is_empty());
        assert_eq!(
            sm.handle_bytes(b"z"),
            vec![PrefixAction::Forward(b"z".to_vec())]
        );
    }

    #[test]
    fn mux_keys_are_classified_for_the_launcher() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'0']),
            vec![PrefixAction::SwitchLead]
        );
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'3']),
            vec![PrefixAction::SwitchSlot(3)]
        );
        assert_eq!(sm.handle_bytes(&[0x1d, b'l']), vec![PrefixAction::ShowList]);
    }

    #[test]
    fn prefix_then_p_pauses_the_run() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(sm.handle_bytes(&[0x1d, b'p']), vec![PrefixAction::PauseRun]);
        assert_eq!(sm.handle_bytes(&[0x1d, b'P']), vec![PrefixAction::PauseRun]);
    }

    #[test]
    fn overlay_digit_switches_and_esc_hides() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(sm.handle_bytes(&[0x1d, b'l']), vec![PrefixAction::ShowList]);
        assert_eq!(sm.handle_bytes(b"2"), vec![PrefixAction::SwitchSlot(2)]);
        assert_eq!(sm.handle_bytes(&[0x1d, b'l']), vec![PrefixAction::ShowList]);
        assert_eq!(sm.handle_bytes(&[0x1b]), vec![PrefixAction::HideOverlay]);
    }

    #[test]
    fn prefix_then_a_prompts_and_y_n_decide() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'a']),
            vec![PrefixAction::ShowApproval]
        );
        assert_eq!(
            sm.handle_bytes(b"y"),
            vec![PrefixAction::DecideApproval(true)]
        );
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'A']),
            vec![PrefixAction::ShowApproval]
        );
        assert_eq!(
            sm.handle_bytes(b"n"),
            vec![PrefixAction::DecideApproval(false)]
        );
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'a']),
            vec![PrefixAction::ShowApproval]
        );
        assert_eq!(sm.handle_bytes(&[0x1b]), vec![PrefixAction::HideOverlay]);
    }

    #[test]
    fn prefix_then_e_shows_events_and_any_key_hides() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'e']),
            vec![PrefixAction::ShowEvents]
        );
        assert_eq!(sm.handle_bytes(b"x"), vec![PrefixAction::HideOverlay]);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'E']),
            vec![PrefixAction::ShowEvents]
        );
        assert_eq!(sm.handle_bytes(&[0x1d]), vec![PrefixAction::HideOverlay]);
    }

    #[test]
    fn prefix_then_t_lists_sessions_and_digit_attaches() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b't']),
            vec![PrefixAction::ShowTakeover]
        );
        assert_eq!(sm.handle_bytes(b"2"), vec![PrefixAction::SwitchSlot(2)]);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b'T']),
            vec![PrefixAction::ShowTakeover]
        );
        assert_eq!(sm.handle_bytes(b"t"), vec![PrefixAction::HideOverlay]);
    }

    #[test]
    fn reset_leaves_passthrough() {
        let mut sm = PrefixMachine::new(0x1d);
        assert_eq!(
            sm.handle_bytes(&[0x1d, b't']),
            vec![PrefixAction::ShowTakeover]
        );
        sm.reset();
        assert_eq!(
            sm.handle_bytes(b"2"),
            vec![PrefixAction::Forward(b"2".to_vec())]
        );
    }
}

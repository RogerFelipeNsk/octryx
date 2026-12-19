//! Extrator de sequências OSC (`ESC ] <code> ; <data> BEL|ST`) e detector de `CSI 6 n`
//! em fluxo contínuo de bytes (suportando sequências fragmentadas entre leituras).

use octryx_core::OscSequence;

const MAX_OSC_CODE_BYTES: usize = 16;
const MAX_OSC_DATA_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OscState {
    Normal,
    AfterEsc,
    InCode,
    InData,
    InDataEsc,
    IgnoreUntilTerminator,
    IgnoreEsc,
}

/// Máquina de estados incremental para extrair sequências OSC de um fluxo bruto de PTY.
#[derive(Debug, Clone)]
pub struct OscExtractor {
    state: OscState,
    code_buf: Vec<u8>,
    code: u32,
    data_buf: Vec<u8>,
}

impl Default for OscExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl OscExtractor {
    /// Cria um novo extrator pronto para receber bytes em fluxo.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: OscState::Normal,
            code_buf: Vec::with_capacity(MAX_OSC_CODE_BYTES),
            code: 0,
            data_buf: Vec::new(),
        }
    }

    /// Indica se o extrator está atualmente dentro do corpo de uma sequência OSC.
    #[must_use]
    pub fn is_inside_osc(&self) -> bool {
        !matches!(self.state, OscState::Normal | OscState::AfterEsc)
    }

    /// Processa um único byte do fluxo e devolve uma `OscSequence` quando completa.
    pub fn feed_byte(&mut self, byte: u8) -> Option<OscSequence> {
        match self.state {
            OscState::Normal => {
                if byte == 0x1b {
                    self.state = OscState::AfterEsc;
                }
                None
            }
            OscState::AfterEsc => {
                if byte == b']' {
                    self.code_buf.clear();
                    self.data_buf.clear();
                    self.state = OscState::InCode;
                } else if byte == 0x1b {
                    self.state = OscState::AfterEsc;
                } else {
                    self.state = OscState::Normal;
                }
                None
            }
            OscState::InCode => match byte {
                b'0'..=b'9' => {
                    if self.code_buf.len() < MAX_OSC_CODE_BYTES {
                        self.code_buf.push(byte);
                    } else {
                        self.state = OscState::IgnoreUntilTerminator;
                    }
                    None
                }
                b';' => {
                    let parsed = std::str::from_utf8(&self.code_buf)
                        .ok()
                        .filter(|s| !s.is_empty())
                        .and_then(|s| s.parse::<u32>().ok());
                    if let Some(code) = parsed {
                        self.code = code;
                        self.data_buf.clear();
                        self.state = OscState::InData;
                    } else {
                        self.state = OscState::IgnoreUntilTerminator;
                    }
                    None
                }
                0x07 => {
                    self.state = OscState::Normal;
                    None
                }
                0x1b => {
                    self.state = OscState::IgnoreEsc;
                    None
                }
                _ => {
                    self.state = OscState::IgnoreUntilTerminator;
                    None
                }
            },
            OscState::InData => match byte {
                0x07 => {
                    let seq = self.finish_sequence();
                    self.state = OscState::Normal;
                    Some(seq)
                }
                0x1b => {
                    self.state = OscState::InDataEsc;
                    None
                }
                other => {
                    if self.data_buf.len() < MAX_OSC_DATA_BYTES {
                        self.data_buf.push(other);
                    } else {
                        self.data_buf.clear();
                        self.state = OscState::IgnoreUntilTerminator;
                    }
                    None
                }
            },
            OscState::InDataEsc => match byte {
                b'\\' => {
                    let seq = self.finish_sequence();
                    self.state = OscState::Normal;
                    Some(seq)
                }
                b']' => {
                    self.code_buf.clear();
                    self.data_buf.clear();
                    self.state = OscState::InCode;
                    None
                }
                0x1b => {
                    self.state = OscState::InDataEsc;
                    None
                }
                _ => {
                    self.data_buf.clear();
                    self.state = OscState::Normal;
                    None
                }
            },
            OscState::IgnoreUntilTerminator => {
                if byte == 0x07 {
                    self.state = OscState::Normal;
                } else if byte == 0x1b {
                    self.state = OscState::IgnoreEsc;
                }
                None
            }
            OscState::IgnoreEsc => match byte {
                b'\\' => {
                    self.state = OscState::Normal;
                    None
                }
                b']' => {
                    self.code_buf.clear();
                    self.data_buf.clear();
                    self.state = OscState::InCode;
                    None
                }
                0x1b => {
                    self.state = OscState::IgnoreEsc;
                    None
                }
                _ => {
                    self.state = OscState::Normal;
                    None
                }
            },
        }
    }

    /// Processa um slice de bytes e retorna todas as sequências OSC completadas neste bloco.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<OscSequence> {
        let mut out = Vec::new();
        for &byte in bytes {
            if let Some(seq) = self.feed_byte(byte) {
                out.push(seq);
            }
        }
        out
    }

    fn finish_sequence(&mut self) -> OscSequence {
        let data = String::from_utf8_lossy(&self.data_buf).into_owned();
        self.data_buf.clear();
        self.code_buf.clear();
        OscSequence {
            code: self.code,
            data,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Csi6nState {
    Idle,
    Esc,
    Csi,
    Csi6,
}

/// Detector incremental para consultas de posição de cursor `CSI 6 n` (`ESC [ 6 n`).
#[derive(Debug, Clone)]
pub struct Csi6nDetector {
    state: Csi6nState,
}

impl Default for Csi6nDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl Csi6nDetector {
    /// Cria um novo detector no estado inicial.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Csi6nState::Idle,
        }
    }

    /// Reseta o detector (por exemplo, ao entrar em uma sequência OSC).
    pub fn reset(&mut self) {
        self.state = Csi6nState::Idle;
    }

    /// Alimenta um byte e retorna `true` se completou exatamente `ESC [ 6 n`.
    pub fn feed_byte(&mut self, byte: u8) -> bool {
        match (self.state, byte) {
            (_, 0x1b) => {
                self.state = Csi6nState::Esc;
                false
            }
            (Csi6nState::Esc, b'[') => {
                self.state = Csi6nState::Csi;
                false
            }
            (Csi6nState::Csi, b'6') => {
                self.state = Csi6nState::Csi6;
                false
            }
            (Csi6nState::Csi6, b'n') => {
                self.state = Csi6nState::Idle;
                true
            }
            _ => {
                self.state = Csi6nState::Idle;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_osc_with_bel_and_st() {
        let mut ext = OscExtractor::new();
        let seqs = ext.feed(b"\x1b]0;janela\x07texto\x1b]7;file:///tmp\x1b\\");
        assert_eq!(
            seqs,
            vec![
                OscSequence {
                    code: 0,
                    data: "janela".to_string(),
                },
                OscSequence {
                    code: 7,
                    data: "file:///tmp".to_string(),
                },
            ]
        );
    }

    #[test]
    fn extracts_osc_split_across_two_and_three_reads() {
        let mut ext = OscExtractor::new();

        // Quebrado em 2 leituras exatamente no terminador ST (ESC + \)
        assert!(ext.feed(b"prefixo\x1b]7501;state=idle\x1b").is_empty());
        assert_eq!(
            ext.feed(b"\\sufixo"),
            vec![OscSequence {
                code: 7501,
                data: "state=idle".to_string(),
            }]
        );

        // Quebrado em 3 leituras
        assert!(ext.feed(b"\x1b]75").is_empty());
        assert!(ext.feed(b"01;state=work").is_empty());
        assert_eq!(
            ext.feed(b"ing:app=codex\x07"),
            vec![OscSequence {
                code: 7501,
                data: "state=working:app=codex".to_string(),
            }]
        );
    }

    #[test]
    fn extracts_phase0_codex_sequences_in_single_and_split_reads() {
        let mut ext = OscExtractor::new();
        let payload = concat!(
            "\x1b]7501;state=working:app=codex\x07",
            "frame...",
            "\x1b]7501;state=blocked:app=codex:kind=permission\x1b\\",
            "\x1b]7501;state=clear\x07",
        );
        let seqs = ext.feed(payload.as_bytes());
        assert_eq!(
            seqs,
            vec![
                OscSequence {
                    code: 7501,
                    data: "state=working:app=codex".to_string(),
                },
                OscSequence {
                    code: 7501,
                    data: "state=blocked:app=codex:kind=permission".to_string(),
                },
                OscSequence {
                    code: 7501,
                    data: "state=clear".to_string(),
                },
            ]
        );
    }

    #[test]
    fn ignores_malformed_osc_and_recovers_for_next() {
        let mut ext = OscExtractor::new();
        let seqs = ext.feed(b"\x1b]semcodigo\x07\x1b]123\x07\x1b]7501;state=clear\x07");
        assert_eq!(
            seqs,
            vec![OscSequence {
                code: 7501,
                data: "state=clear".to_string(),
            }]
        );
    }

    #[test]
    fn csi_6n_detector_handles_split_reads() {
        let mut det = Csi6nDetector::new();
        assert!(!det.feed_byte(0x1b));
        assert!(!det.feed_byte(b'['));
        assert!(!det.feed_byte(b'6'));
        assert!(det.feed_byte(b'n'));
        assert!(!det.feed_byte(b'n'));
    }
}

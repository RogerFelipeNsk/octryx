//! Contrato compartilhado entre sessões PTY (`octryx-pty`) e adapters (`octryx-adapters`).
//!
//! Criado pelo lead na preparação da EXEC-003 para que as duas trilhas paralelas
//! dependam de uma interface comum sem tocar nos mesmos arquivos. Ver
//! `docs/architecture.md` §9 (estado da sessão e detecção de estado).

use std::fmt;

use serde::{Deserialize, Serialize};

/// Papel de uma sessão de agente numa run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRole {
    /// Agente que planeja e delega.
    Lead,
    /// Agente que executa tasks.
    Worker,
    /// Agente que revisa entregas (modo oneshot).
    Reviewer,
}

/// Estado observável de uma sessão de agente (§9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionState {
    /// Processo iniciado, harness ainda carregando.
    Starting,
    /// Prompt livre, aguardando entrada.
    Idle,
    /// Processando um turno.
    Busy,
    /// Aguardando decisão (pergunta ou pedido de permissão). Nunca injetar input.
    NeedsAttention,
    /// Processo terminou.
    Exited {
        /// Código de saída, quando conhecido.
        code: Option<i32>,
    },
}

impl SessionState {
    /// Indica se a sessão terminou.
    #[must_use]
    pub fn is_exited(&self) -> bool {
        matches!(self, Self::Exited { .. })
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("starting"),
            Self::Idle => f.write_str("idle"),
            Self::Busy => f.write_str("busy"),
            Self::NeedsAttention => f.write_str("needs_attention"),
            Self::Exited { code: Some(c) } => write!(f, "exited({c})"),
            Self::Exited { code: None } => f.write_str("exited"),
        }
    }
}

/// De onde veio a evidência de uma mudança de estado, da mais para a menos confiável (§9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateSource {
    /// Sinal nativo no fluxo do PTY (ex.: `OSC 7501` do Codex).
    Osc,
    /// Hook do harness injetado por sessão.
    Hook,
    /// Atividade da sessão nas tools MCP do Octryx.
    Mcp,
    /// Leitura da tela do emulador de terminal.
    Screen,
    /// Ausência de saída por um intervalo.
    Silence,
    /// Ciclo de vida do processo (spawn, exit).
    Process,
}

/// Mudança de estado detectada por um adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateChange {
    /// Novo estado.
    pub state: SessionState,
    /// Fonte da evidência.
    pub source: StateSource,
    /// Detalhe legível (ex.: nome do hook, sequência OSC, regex que casou).
    pub detail: String,
}

/// Sequência OSC (`ESC ] <code> ; <data> BEL|ST`) extraída do fluxo de saída do PTY.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OscSequence {
    /// Número da sequência (ex.: `7501`, `0`, `7`).
    pub code: u32,
    /// Conteúdo depois do primeiro `;`, sem o terminador.
    pub data: String,
}

/// Tipo de modal de inicialização de um harness (D27).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupDialogKind {
    /// "Confiar nesta pasta?" — só é respondido automaticamente em worktree gerenciado pelo Octryx.
    FolderTrust,
    /// "Atualização disponível" — sempre pulado.
    UpdateAvailable,
    /// Anúncio ou banner dispensável.
    Announcement,
}

/// Modal de inicialização reconhecido por um adapter, com a resposta que o dispensa (D27).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupDialog {
    /// Tipo do modal.
    pub kind: StartupDialogKind,
    /// Bytes que respondem ao modal (ex.: `\r`, `\x1b`, seta + `\r`), aplicados pelo daemon conforme a política.
    pub response: Vec<u8>,
    /// Detalhe legível (texto ou regex que casou).
    pub detail: String,
}

/// Visão somente leitura da tela de um emulador de terminal.
///
/// Implementada pelo emulador de `octryx-pty`; consumida pelos detectores de `octryx-adapters`.
pub trait ScreenView {
    /// Tamanho da tela em `(colunas, linhas)`.
    fn size(&self) -> (u16, u16);

    /// Texto de uma linha (0 = topo), sem atributos e sem espaços à direita.
    fn row_text(&self, row: u16) -> String;

    /// Posição do cursor em `(linha, coluna)`.
    fn cursor(&self) -> (u16, u16);

    /// Texto da tela inteira, uma linha por linha de tela.
    fn text(&self) -> String {
        let (_, rows) = self.size();
        (0..rows)
            .map(|r| self.row_text(r))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeScreen(Vec<&'static str>);

    impl ScreenView for FakeScreen {
        fn size(&self) -> (u16, u16) {
            (80, u16::try_from(self.0.len()).unwrap_or(u16::MAX))
        }
        fn row_text(&self, row: u16) -> String {
            self.0
                .get(usize::from(row))
                .copied()
                .unwrap_or("")
                .to_string()
        }
        fn cursor(&self) -> (u16, u16) {
            (0, 0)
        }
    }

    #[test]
    fn screen_text_joins_rows() {
        let s = FakeScreen(vec!["a", "b"]);
        assert_eq!(s.text(), "a\nb");
    }

    #[test]
    fn session_state_serializes_with_tag() {
        let json = serde_json::to_string(&SessionState::Exited { code: Some(1) }).unwrap();
        assert_eq!(json, r#"{"state":"exited","code":1}"#);
        assert_eq!(SessionState::NeedsAttention.to_string(), "needs_attention");
    }
}

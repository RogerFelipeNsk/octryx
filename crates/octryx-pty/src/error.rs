//! Erros do crate `octryx-pty`.

use std::io;
use std::path::PathBuf;

use octryx_core::SessionId;
use thiserror::Error;

/// Erros retornados pelas operações de sessão PTY, emulação e gerenciamento.
#[derive(Debug, Error)]
pub enum PtyError {
    /// Dimensões inválidas de terminal (colunas ou linhas iguais a zero).
    #[error("tamanho de terminal inválido: {cols}x{rows} (colunas e linhas devem ser > 0)")]
    InvalidSize { cols: u16, rows: u16 },

    /// Diretório de trabalho ausente ou não é um diretório.
    #[error("diretório de trabalho inválido ou inacessível: {0}")]
    InvalidCwd(PathBuf),

    /// Sessão já registrada no `SessionManager` com o mesmo id.
    #[error("já existe sessão registrada com id '{0}'")]
    SessionAlreadyExists(SessionId),

    /// Sessão não encontrada no `SessionManager`.
    #[error("sessão '{0}' não encontrada")]
    SessionNotFound(SessionId),

    /// Falha de I/O ao operar o PTY ou o arquivo de log bruto.
    #[error("erro de I/O no PTY: {0}")]
    Io(#[from] io::Error),

    /// Falha reportada pelo backend `portable-pty` ou estado interno inválido.
    #[error("erro no PTY: {0}")]
    Pty(String),

    /// Erro ao enviar sinal ao grupo de processos.
    #[error("erro ao enviar sinal para o grupo de processos {pgid}: {source}")]
    Signal {
        pgid: i32,
        source: nix::errno::Errno,
    },
}

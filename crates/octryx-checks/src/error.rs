//! Erros do crate `octryx-checks`.

use thiserror::Error;

/// Erros produzidos na execução dos checks determinísticos.
#[derive(Debug, Error)]
pub enum ChecksError {
    /// Comando `git` retornou erro.
    #[error("git {args} falhou: {stderr}")]
    GitFailed {
        /// Argumentos executados.
        args: String,
        /// Saída de erro do git.
        stderr: String,
    },

    /// Padrão glob inválido em `allowed_paths`.
    #[error("padrão glob inválido '{pattern}': {source}")]
    InvalidGlob {
        /// Padrão informado.
        pattern: String,
        /// Erro do `globset`.
        source: globset::Error,
    },

    /// Falha ao iniciar subprocesso de check ou git.
    #[error("falha ao executar '{command}': {source}")]
    SpawnFailed {
        /// Comando.
        command: String,
        /// Erro de I/O.
        source: std::io::Error,
    },

    /// Parâmetro inválido (ex.: ref git vazia ou começando com `-`).
    #[error("parâmetro inválido: {0}")]
    InvalidInput(String),

    /// Execução cancelada externamente (ex.: pausa de run).
    #[error("execução de '{command}' cancelada")]
    CommandCancelled {
        /// Comando cancelado.
        command: String,
    },

    /// Erro de I/O.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

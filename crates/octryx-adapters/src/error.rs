//! Erros de preparação, materialização e leitura de fixtures.

use std::io;
use std::path::Path;

use thiserror::Error;

/// Falha ao montar um plano, gravar arquivos da sessão ou reproduzir um fixture.
#[derive(Debug, Error)]
pub enum AdapterError {
    /// O adapter não implementa a operação pedida (ex.: revisor oneshot).
    #[error("adapter {adapter} não suporta {operation}")]
    Unsupported {
        /// Adapter.
        adapter: String,
        /// Operação.
        operation: String,
    },
    /// O caminho relativo sai de `workdir` ou de `session_dir`.
    #[error("caminho escapa do diretório da sessão: {path}")]
    PathEscape {
        /// Caminho recusado.
        path: String,
    },

    /// Já existe um arquivo sem o marcador desta sessão (F6, D17).
    #[error("recusa sobrescrever arquivo sem marcador do Octryx: {path}")]
    UnmarkedOverwrite {
        /// Caminho que permaneceria intacto.
        path: String,
    },

    /// `PlannedFile::marker` é verdadeiro, mas o conteúdo novo não identifica a sessão.
    #[error(
        "arquivo {path} está marcado como do Octryx, mas o conteúdo não traz o marcador da sessão"
    )]
    MissingMarker {
        /// Caminho planejado.
        path: String,
    },

    /// O destino existe e não é um arquivo regular.
    #[error("{path} existe e não é um arquivo")]
    NotAFile {
        /// Caminho encontrado.
        path: String,
    },

    /// `workdir` não contém `.git` e o plano pede alterações em `info/exclude`.
    #[error("repositório git não encontrado em {workdir}")]
    GitDirNotFound {
        /// Diretório de trabalho consultado.
        workdir: String,
    },

    /// `.git` de worktree ligado não aponta para um gitdir utilizável.
    #[error(".git do worktree é inválido: {reason}")]
    InvalidGitDir {
        /// Motivo.
        reason: String,
    },

    /// Padrão de exclude vazio ou com quebra de linha.
    #[error("padrão de exclude inválido: {pattern}")]
    InvalidExclude {
        /// Padrão recusado.
        pattern: String,
    },

    /// Configuração do adapter que não dá para transformar num plano.
    #[error("adapter inválido: {reason}")]
    InvalidAdapter {
        /// Motivo.
        reason: String,
    },

    /// stdin de hook ilegível ou sem nome de evento.
    #[error("hook {harness}/{name} inválido: {reason}")]
    InvalidHook {
        /// Harness informado ao parser.
        harness: String,
        /// Nome do evento informado ao parser.
        name: String,
        /// Motivo.
        reason: String,
    },

    /// Expressão regular de prompt ou permissão recusada pelo `regex`.
    #[error("regex inválida: {0}")]
    Regex(#[from] regex::Error),

    /// Linha de fixture que não segue o formato da TASK-B1.
    #[error("fixture inválido na linha {line}: {reason}")]
    InvalidFixture {
        /// Número da linha no arquivo (1-based), contando comentários.
        line: usize,
        /// Motivo.
        reason: String,
    },

    /// Falha de filesystem.
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl AdapterError {
    pub(crate) fn path_escape(path: &Path) -> Self {
        Self::PathEscape {
            path: path.display().to_string(),
        }
    }

    pub(crate) fn unmarked(path: &Path) -> Self {
        Self::UnmarkedOverwrite {
            path: path.display().to_string(),
        }
    }
}

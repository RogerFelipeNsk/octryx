//! Erros do event bus embutido.

use octryx_core::TaskId;
use thiserror::Error;

/// Erros retornados pelas operações de `EventBus`.
#[derive(Debug, Error)]
pub enum BusError {
    #[error("erro no SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("erro de serialização JSON: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("conflito de CAS na task '{task_id}': revisão esperada {expected}, atual {actual:?}")]
    CasConflict {
        task_id: TaskId,
        expected: u64,
        actual: Option<u64>,
    },

    #[error("evento inválido para armazenamento: {0}")]
    InvalidEvent(String),

    #[error("conflito de configuração do consumer '{name}': {reason}")]
    ConsumerConfigMismatch { name: String, reason: String },

    #[error("consumer '{0}' não encontrado")]
    ConsumerNotFound(String),

    #[error("entrega pendente ({consumer}, seq={seq}) não encontrada")]
    PendingNotFound { consumer: String, seq: u64 },

    #[error("argumento inválido: {0}")]
    InvalidArgument(String),

    #[error("barramento de eventos encerrado")]
    BusClosed,
}

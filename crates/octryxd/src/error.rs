//! Erros do serviço Core e mapeamento para códigos JSON-RPC da Control API.

use octryx_bus::BusError;
use octryx_core::{TaskId, TaskValidationError, TransitionError};
use serde_json::Value;
use thiserror::Error;

pub const RPC_ERR_INVALID_TRANSITION: i64 = -32001;
pub const RPC_ERR_VALIDATION_FAILED: i64 = -32002;
pub const RPC_ERR_NOT_FOUND: i64 = -32003;
pub const RPC_ERR_CAS_CONFLICT: i64 = -32004;

/// Erros de domínio/execução produzidos pelo `CoreService`.
#[derive(Debug, Error)]
pub enum CoreServiceError {
    #[error(transparent)]
    InvalidTransition(#[from] TransitionError),

    #[error(transparent)]
    ValidationFailed(#[from] TaskValidationError),

    #[error("task '{0}' não encontrada")]
    NotFound(TaskId),

    #[error("{0}")]
    CasConflict(String),

    #[error("erro interno no event bus: {0}")]
    Bus(BusError),

    #[error("{0}")]
    Config(String),
}

impl From<BusError> for CoreServiceError {
    fn from(err: BusError) -> Self {
        match err {
            BusError::CasConflict {
                task_id,
                expected: 0,
                actual: Some(_),
            } => Self::CasConflict(format!("task '{task_id}' já existe (id duplicado)")),
            BusError::CasConflict { .. } => Self::CasConflict(err.to_string()),
            other => Self::Bus(other),
        }
    }
}

impl CoreServiceError {
    /// Converte o erro para `(code, message, optional_data)` no padrão JSON-RPC 2.0.
    #[must_use]
    pub fn to_rpc(&self) -> (i64, String, Option<Value>) {
        match self {
            Self::InvalidTransition(err) => (RPC_ERR_INVALID_TRANSITION, err.to_string(), None),
            Self::ValidationFailed(err) => {
                let items: Vec<Value> = err
                    .errors
                    .iter()
                    .map(|fe| {
                        serde_json::json!({
                            "field": fe.field,
                            "reason": fe.reason,
                        })
                    })
                    .collect();
                (
                    RPC_ERR_VALIDATION_FAILED,
                    err.to_string(),
                    Some(serde_json::json!({ "errors": items })),
                )
            }
            Self::NotFound(id) => (
                RPC_ERR_NOT_FOUND,
                format!("task '{id}' não encontrada"),
                None,
            ),
            Self::CasConflict(msg) => (RPC_ERR_CAS_CONFLICT, msg.clone(), None),
            Self::Bus(err) => (-32603, err.to_string(), None),
            Self::Config(err) => (-32603, err.clone(), None),
        }
    }
}

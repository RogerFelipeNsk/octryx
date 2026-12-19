//! Erros de validação e domínio de `octryx-core`.

use std::fmt;
use thiserror::Error;

/// Erro de validação para identificadores, subjects e filtros.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{kind} inválido '{value}': {reason}")]
pub struct ValidationError {
    /// Tipo do valor validado (ex.: `TaskId`, `Subject`).
    pub kind: &'static str,
    /// Valor recebido.
    pub value: String,
    /// Motivo da rejeição.
    pub reason: String,
}

impl ValidationError {
    /// Cria um erro de validação.
    #[must_use]
    pub fn new(kind: &'static str, value: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            kind,
            value: value.into(),
            reason: reason.into(),
        }
    }
}

/// Erro associado a um campo específico durante a validação de um contrato ou entidade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    /// Caminho do campo (ex.: `limits.max_rounds`, `allowed_paths[0]`).
    pub field: String,
    /// Motivo da rejeição.
    pub reason: String,
}

impl FieldError {
    /// Cria um erro de campo.
    #[must_use]
    pub fn new(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.reason)
    }
}

/// Conjunto de todos os problemas encontrados na validação de um contrato `Task`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub struct TaskValidationError {
    /// Lista não vazia de erros encontrados.
    pub errors: Vec<FieldError>,
}

impl TaskValidationError {
    /// Cria um erro composto a partir da lista de problemas.
    #[must_use]
    pub fn new(errors: Vec<FieldError>) -> Self {
        Self { errors }
    }
}

impl fmt::Display for TaskValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "contrato de task inválido ({} erro(s)): ",
            self.errors.len()
        )?;
        for (idx, err) in self.errors.iter().enumerate() {
            if idx > 0 {
                write!(f, "; ")?;
            }
            write!(f, "{err}")?;
        }
        Ok(())
    }
}

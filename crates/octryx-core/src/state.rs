//! Máquina de estados pura da task e projeção orientada a eventos (§8).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{Event, Task, TaskStatus};
use crate::ids::{Participant, RunId, TaskId};

/// Regra de permissão para uma transição.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorRule {
    Core,
    Human,
    CoreOrHuman,
}

impl ActorRule {
    const fn label(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::Human => "human",
            Self::CoreOrHuman => "core ou human",
        }
    }

    fn allows(self, actor: &Participant) -> bool {
        match self {
            Self::Core => matches!(actor, Participant::Core),
            Self::Human => matches!(actor, Participant::Human),
            Self::CoreOrHuman => matches!(actor, Participant::Core | Participant::Human),
        }
    }
}

/// Efeito aplicado sobre `round` e `rounds_total` durante a transição.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoundEffect {
    Keep,
    StartFirst,
    Increment,
    ResetToFirst,
}

struct TransitionRule {
    from: TaskStatus,
    to: TaskStatus,
    event_type: &'static str,
    actor: ActorRule,
    round_effect: RoundEffect,
}

/// Tabela canônica de transições da §8 (excluindo criação a partir de estado inexistente).
const TRANSITIONS: &[TransitionRule] = &[
    TransitionRule {
        from: TaskStatus::Created,
        to: TaskStatus::Assigned,
        event_type: "assigned",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Assigned,
        to: TaskStatus::InProgress,
        event_type: "started",
        actor: ActorRule::Core,
        round_effect: RoundEffect::StartFirst,
    },
    TransitionRule {
        from: TaskStatus::InProgress,
        to: TaskStatus::Submitted,
        event_type: "submitted",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::InProgress,
        to: TaskStatus::Blocked,
        event_type: "blocked",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    // Entrega que mexe em config de agente e o humano negou: volta ao worker na mesma rodada (F2).
    TransitionRule {
        from: TaskStatus::Submitted,
        to: TaskStatus::InProgress,
        event_type: "returned",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Submitted,
        to: TaskStatus::Checking,
        event_type: "checking",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Checking,
        to: TaskStatus::ChangesRequested,
        event_type: "checks.failed",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Checking,
        to: TaskStatus::Reviewing,
        event_type: "checks.passed",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Reviewing,
        to: TaskStatus::Approved,
        event_type: "approved",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Reviewing,
        to: TaskStatus::ChangesRequested,
        event_type: "changes_requested",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::ChangesRequested,
        to: TaskStatus::InProgress,
        event_type: "resumed",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Increment,
    },
    TransitionRule {
        from: TaskStatus::InProgress,
        to: TaskStatus::Escalated,
        event_type: "escalated",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::InProgress,
        to: TaskStatus::InProgress,
        event_type: "reassigned",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Checking,
        to: TaskStatus::Escalated,
        event_type: "escalated",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::ChangesRequested,
        to: TaskStatus::Escalated,
        event_type: "escalated",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Reviewing,
        to: TaskStatus::Escalated,
        event_type: "escalated",
        actor: ActorRule::Core,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Escalated,
        to: TaskStatus::Checking,
        event_type: "checks_resumed",
        actor: ActorRule::Human,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Escalated,
        to: TaskStatus::Reviewing,
        event_type: "review_resumed",
        actor: ActorRule::Human,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Escalated,
        to: TaskStatus::InProgress,
        event_type: "resumed",
        actor: ActorRule::Human,
        round_effect: RoundEffect::ResetToFirst,
    },
    TransitionRule {
        from: TaskStatus::Blocked,
        to: TaskStatus::InProgress,
        event_type: "resumed",
        actor: ActorRule::Human,
        round_effect: RoundEffect::ResetToFirst,
    },
    TransitionRule {
        from: TaskStatus::Created,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Assigned,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::InProgress,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Reviewing,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::ChangesRequested,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Blocked,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
    TransitionRule {
        from: TaskStatus::Escalated,
        to: TaskStatus::Cancelled,
        event_type: "cancelled",
        actor: ActorRule::CoreOrHuman,
        round_effect: RoundEffect::Keep,
    },
];

/// Erro retornado pela máquina de estados pura `transition()`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransitionError {
    /// O estado atual já é terminal (`APPROVED` ou `CANCELLED`).
    #[error("estado terminal {status:?} rejeita transição para {attempted:?}")]
    TerminalState {
        status: TaskStatus,
        attempted: TaskStatus,
    },

    /// O par `(from, to)` não existe no diagrama de estados.
    #[error("transição inválida de {from:?} para {to:?}")]
    InvalidTransition { from: TaskStatus, to: TaskStatus },

    /// O ator não tem permissão para executar esta transição.
    #[error("ator '{actor}' sem permissão para transição {from:?} -> {to:?} (requer {required})")]
    UnauthorizedActor {
        from: TaskStatus,
        to: TaskStatus,
        actor: Participant,
        required: &'static str,
    },

    /// O evento de reatribuição não troca o responsável registrado.
    #[error("reatribuição inválida: {reason}")]
    InvalidReassignment { reason: String },
}

/// Erro ao projetar um evento em `TaskState::apply()`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ApplyError {
    #[error(transparent)]
    Transition(#[from] TransitionError),

    #[error("task '{0}' já existe ao aplicar evento 'created'")]
    AlreadyExists(TaskId),

    #[error("task inexistente para o evento '{0}'")]
    NotCreated(String),

    #[error("evento sem task_id para projeção de task")]
    MissingTaskId,

    #[error("evento '{event_type}' incompatível com o estado {from:?}")]
    IncompatibleEvent {
        from: Option<TaskStatus>,
        event_type: String,
    },

    #[error("payload inválido no evento '{event_type}': {reason}")]
    InvalidPayload { event_type: String, reason: String },
}

/// Estado projetado de uma task derivado do log de eventos.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskState {
    pub task_id: TaskId,
    #[serde(default)]
    pub run_id: Option<RunId>,
    pub status: TaskStatus,
    pub round: u32,
    pub rounds_total: u32,
    #[serde(default)]
    pub assignee: Option<Participant>,
    pub revision: u64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub last_diff_hash: Option<String>,
    #[serde(default)]
    pub last_failure_sig: Option<String>,
    #[serde(default)]
    pub contract: Option<Task>,
    /// Commit de onde o worktree do worker partiu, registrado na atribuição. Ausente quando o
    /// Octryx não criou o worktree e em tasks atribuídas antes deste campo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
}

impl TaskState {
    /// Inicializa o estado de uma task na transição `— -> CREATED`.
    pub fn create(
        task: Task,
        actor: &Participant,
        now: DateTime<Utc>,
    ) -> Result<Self, TransitionError> {
        if !ActorRule::Core.allows(actor) {
            return Err(TransitionError::UnauthorizedActor {
                from: TaskStatus::Created,
                to: TaskStatus::Created,
                actor: actor.clone(),
                required: ActorRule::Core.label(),
            });
        }

        Ok(Self {
            task_id: task.id.clone(),
            run_id: task.run_id.clone(),
            status: TaskStatus::Created,
            round: 0,
            rounds_total: 0,
            assignee: task.assignee.clone(),
            revision: 1,
            created_at: now,
            updated_at: now,
            last_diff_hash: None,
            last_failure_sig: None,
            contract: Some(task),
            base_commit: None,
        })
    }

    /// Contrato com `base_ref` trocado pelo commit de onde o worktree partiu, quando registrado.
    /// É a base dos diffs em checks, revisão e retomada.
    #[must_use]
    pub fn contract_on_base(&self) -> Option<Task> {
        let mut contract = self.contract.clone()?;
        if let Some(ref base_commit) = self.base_commit {
            contract.base_ref.clone_from(base_commit);
        }
        Some(contract)
    }

    /// Aplica um evento `tasks.<id>.*` sobre o estado opcional atual, produzindo o novo estado.
    pub fn apply(current: Option<&Self>, event: &Event) -> Result<Self, ApplyError> {
        if event.event_type == "created" {
            if let Some(existing) = current {
                return Err(ApplyError::AlreadyExists(existing.task_id.clone()));
            }
            let task: Task = serde_json::from_value(event.payload.clone()).map_err(|err| {
                ApplyError::InvalidPayload {
                    event_type: event.event_type.clone(),
                    reason: err.to_string(),
                }
            })?;
            return Ok(Self::create(task, &event.source, event.ts)?);
        }

        let Some(state) = current else {
            return Err(ApplyError::NotCreated(event.event_type.clone()));
        };

        if let Some(ref ev_task_id) = event.task_id
            && ev_task_id != &state.task_id
        {
            return Err(ApplyError::IncompatibleEvent {
                from: Some(state.status),
                event_type: format!(
                    "{} (task_id {ev_task_id} != {})",
                    event.event_type, state.task_id
                ),
            });
        }

        if state.status.is_terminal() {
            let attempted = TRANSITIONS
                .iter()
                .find(|rule| rule.event_type == event.event_type)
                .map_or(state.status, |rule| rule.to);
            return Err(TransitionError::TerminalState {
                status: state.status,
                attempted,
            }
            .into());
        }

        if event.event_type == "base_updated" {
            let base_commit = event
                .payload
                .get("base_commit")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| ApplyError::InvalidPayload {
                    event_type: event.event_type.clone(),
                    reason: "campo 'base_commit' ausente ou inválido".to_string(),
                })?;
            if let Some(prev) = event.payload.get("previous_base_commit")
                && !prev.is_null()
                && !prev.is_string()
            {
                return Err(ApplyError::InvalidPayload {
                    event_type: event.event_type.clone(),
                    reason: "campo 'previous_base_commit' inválido: esperado texto ou null"
                        .to_string(),
                });
            }
            if let Some(raw_req) = event.payload.get("requested_by") {
                serde_json::from_value::<Participant>(raw_req.clone()).map_err(|err| {
                    ApplyError::InvalidPayload {
                        event_type: event.event_type.clone(),
                        reason: format!("campo 'requested_by' inválido: {err}"),
                    }
                })?;
            }
            return Ok(state.update_base(base_commit.to_string(), &event.source, event.ts)?);
        }

        let rule = TRANSITIONS
            .iter()
            .find(|r| r.from == state.status && r.event_type == event.event_type)
            .ok_or_else(|| ApplyError::IncompatibleEvent {
                from: Some(state.status),
                event_type: event.event_type.clone(),
            })?;

        let mut next = transition(state, rule.to, &event.source, event.ts)?;

        if event.event_type == "reassigned" {
            let from: Participant =
                serde_json::from_value(event.payload.get("from").cloned().ok_or_else(|| {
                    ApplyError::InvalidPayload {
                        event_type: event.event_type.clone(),
                        reason: "campo 'from' ausente".to_string(),
                    }
                })?)
                .map_err(|err| ApplyError::InvalidPayload {
                    event_type: event.event_type.clone(),
                    reason: format!("campo 'from' inválido: {err}"),
                })?;
            let to: Participant =
                serde_json::from_value(event.payload.get("to").cloned().ok_or_else(|| {
                    ApplyError::InvalidPayload {
                        event_type: event.event_type.clone(),
                        reason: "campo 'to' ausente".to_string(),
                    }
                })?)
                .map_err(|err| ApplyError::InvalidPayload {
                    event_type: event.event_type.clone(),
                    reason: format!("campo 'to' inválido: {err}"),
                })?;
            next = state.reassign(&from, to, &event.source, event.ts)?;
        }

        if event.event_type == "assigned"
            && let Some(raw_assignee) = event.payload.get("assignee")
        {
            let assignee: Participant =
                serde_json::from_value(raw_assignee.clone()).map_err(|err| {
                    ApplyError::InvalidPayload {
                        event_type: event.event_type.clone(),
                        reason: err.to_string(),
                    }
                })?;
            next.assignee = Some(assignee);
        }

        if matches!(event.event_type.as_str(), "assigned" | "reassigned")
            && let Some(raw_base) = event.payload.get("base_commit")
        {
            let base_commit = raw_base
                .as_str()
                .ok_or_else(|| ApplyError::InvalidPayload {
                    event_type: event.event_type.clone(),
                    reason: "campo 'base_commit' inválido: esperado texto".to_string(),
                })?;
            next.base_commit = Some(base_commit.to_string());
        }

        Ok(next)
    }

    /// Aplica uma transição pura e atualiza o responsável quando o destino for `ASSIGNED`.
    pub fn assign(
        &self,
        assignee: Participant,
        actor: &Participant,
        now: DateTime<Utc>,
    ) -> Result<Self, TransitionError> {
        let mut next = transition(self, TaskStatus::Assigned, actor, now)?;
        next.assignee = Some(assignee);
        Ok(next)
    }

    /// Reatribui uma task `IN_PROGRESS` sem abrir uma época de guardrails.
    pub fn reassign(
        &self,
        from: &Participant,
        to: Participant,
        actor: &Participant,
        now: DateTime<Utc>,
    ) -> Result<Self, TransitionError> {
        if self.status != TaskStatus::InProgress {
            return Err(TransitionError::InvalidTransition {
                from: self.status,
                to: TaskStatus::InProgress,
            });
        }
        if self.assignee.as_ref() != Some(from) {
            return Err(TransitionError::InvalidReassignment {
                reason: format!("responsável atual não corresponde a {from}"),
            });
        }
        if from == &to {
            return Err(TransitionError::InvalidReassignment {
                reason: "o novo responsável deve ser diferente do atual".to_string(),
            });
        }

        let mut next = transition(self, TaskStatus::InProgress, actor, now)?;
        next.assignee = Some(to);
        Ok(next)
    }

    /// Atualiza `base_commit` sem alterar status nem rodada (somente `Core`, em
    /// `ASSIGNED`, `IN_PROGRESS` ou `CHANGES_REQUESTED`).
    pub fn update_base(
        &self,
        base_commit: String,
        actor: &Participant,
        now: DateTime<Utc>,
    ) -> Result<Self, TransitionError> {
        if self.status.is_terminal() {
            return Err(TransitionError::TerminalState {
                status: self.status,
                attempted: self.status,
            });
        }
        if !matches!(
            self.status,
            TaskStatus::Assigned | TaskStatus::InProgress | TaskStatus::ChangesRequested
        ) {
            return Err(TransitionError::InvalidTransition {
                from: self.status,
                to: self.status,
            });
        }
        if !ActorRule::Core.allows(actor) {
            return Err(TransitionError::UnauthorizedActor {
                from: self.status,
                to: self.status,
                actor: actor.clone(),
                required: ActorRule::Core.label(),
            });
        }

        let mut next = self.clone();
        next.base_commit = Some(base_commit);
        next.revision = self.revision + 1;
        next.updated_at = now;
        Ok(next)
    }
}

/// Função pura da máquina de estados da task (§8).
///
/// Não realiza I/O e sempre retorna erro explícito para estado terminal,
/// transição fora da tabela ou ator sem permissão.
pub fn transition(
    state: &TaskState,
    to: TaskStatus,
    actor: &Participant,
    now: DateTime<Utc>,
) -> Result<TaskState, TransitionError> {
    if state.status.is_terminal() {
        return Err(TransitionError::TerminalState {
            status: state.status,
            attempted: to,
        });
    }

    let rule = TRANSITIONS
        .iter()
        .find(|r| r.from == state.status && r.to == to)
        .ok_or(TransitionError::InvalidTransition {
            from: state.status,
            to,
        })?;

    if !rule.actor.allows(actor) {
        return Err(TransitionError::UnauthorizedActor {
            from: state.status,
            to,
            actor: actor.clone(),
            required: rule.actor.label(),
        });
    }

    let (round, rounds_total) = match rule.round_effect {
        RoundEffect::Keep => (state.round, state.rounds_total),
        RoundEffect::StartFirst => (1, state.rounds_total + 1),
        RoundEffect::Increment => (state.round + 1, state.rounds_total + 1),
        RoundEffect::ResetToFirst => (1, state.rounds_total + 1),
    };

    let mut next = state.clone();
    next.status = to;
    next.round = round;
    next.rounds_total = rounds_total;
    next.revision = state.revision + 1;
    next.updated_at = now;
    Ok(next)
}

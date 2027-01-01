//! Tipos centrais do modelo de dados (§7 e §8 da arquitetura).

use chrono::{DateTime, Utc};
use globset::Glob;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::{FieldError, TaskValidationError};
use crate::ids::{DeliveryId, EventId, Participant, RunId, TaskId};
use crate::subject::Subject;

fn default_repo() -> String {
    ".".to_string()
}

fn default_base_ref() -> String {
    "main".to_string()
}

/// Limites determinísticos de execução de uma task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Máximo de rodadas (entre 1 e 10).
    pub max_rounds: u32,
    /// Prazo máximo por rodada, em minutos (> 0).
    pub max_minutes: u32,
    /// Prazo máximo total da task, em minutos (> 0 e >= `max_minutes`).
    pub max_total_minutes: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_rounds: 3,
            max_minutes: 45,
            max_total_minutes: 120,
        }
    }
}

/// Plano imutável. Dependências devem existir antes do consumidor.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryPlan {
    /// Sem identidade explícita, o plano fica restrito à execução original.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<DeliveryId>,
    #[serde(default)]
    pub depends_on: Vec<TaskId>,
    /// Identificadores exclusivos definidos pelo projeto, como db:users ou port:8080.
    #[serde(default)]
    pub resources: Vec<String>,
}

/// Contrato de trabalho de uma task (§7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: TaskId,
    #[serde(default)]
    pub run_id: Option<RunId>,
    #[serde(default)]
    pub parent: Option<TaskId>,
    #[serde(default)]
    pub assignee: Option<Participant>,
    #[serde(default = "default_repo")]
    pub repo: String,
    #[serde(default = "default_base_ref")]
    pub base_ref: String,
    /// Quem criou a task informou `base_ref`. Sem isso, `base_ref` é só o padrão dos diffs e o
    /// worktree parte do `HEAD` do lead. Quem preenche é [`Task::deserialize_request`]; contratos
    /// gravados antes deste campo carregam como omitido.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[schemars(skip)]
    pub base_ref_explicit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryPlan>,
    pub goal: String,
    #[serde(default)]
    pub context: Option<String>,
    pub acceptance: Vec<String>,
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub limits: Limits,
}

impl Task {
    /// Lê o contrato de um pedido de criação, registrando se `base_ref` veio preenchido.
    /// Para usar com `#[serde(deserialize_with)]` nos parâmetros da API.
    pub fn deserialize_request<'de, D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let explicit = value.get("base_ref").is_some();
        let mut task: Self = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        task.base_ref_explicit = explicit;
        Ok(task)
    }

    /// Referência de onde o worktree deve partir, só quando informada na criação.
    #[must_use]
    pub fn requested_base_ref(&self) -> Option<&str> {
        self.base_ref_explicit.then_some(self.base_ref.as_str())
    }

    /// A identidade pertence ao projeto. O daemon valida o projeto de cada execução.
    #[must_use]
    pub fn delivery_id(&self) -> Option<&DeliveryId> {
        self.delivery.as_ref()?.id.as_ref()
    }

    /// Compara apenas o contrato. O projeto é obtido do evento de início da execução.
    #[must_use]
    pub fn shares_delivery(&self, other: &Self) -> bool {
        match (self.delivery_id(), other.delivery_id()) {
            (Some(id), Some(candidate)) => id == candidate && self.repo == other.repo,
            (None, None) => self.run_id.is_some() && self.run_id == other.run_id,
            _ => false,
        }
    }

    /// Valida todas as regras do contrato e retorna todos os problemas encontrados.
    pub fn validate(&self) -> Result<(), TaskValidationError> {
        let mut errors = Vec::new();

        if let Some(plan) = &self.delivery {
            if self.run_id.is_none() || self.assignee.is_some() {
                errors.push(FieldError::new(
                    "delivery",
                    "requer run e atribuição pelo agendador",
                ));
            }
            if plan.depends_on.len() > 64
                || plan
                    .depends_on
                    .iter()
                    .enumerate()
                    .any(|(i, d)| d == &self.id || plan.depends_on[..i].contains(d))
            {
                errors.push(FieldError::new(
                    "delivery.depends_on",
                    "dependência circular, repetida ou limite excedido",
                ));
            }
            if plan.resources.len() > 64
                || plan.resources.iter().any(|s| {
                    s.is_empty()
                        || s.len() > 128
                        || !s.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || b":_.-/".contains(&b)
                        })
                })
            {
                errors.push(FieldError::new(
                    "delivery.resources",
                    "use identificadores minúsculos, como db:users",
                ));
            }
        }
        if self.goal.trim().is_empty() {
            errors.push(FieldError::new("goal", "não pode ser vazio"));
        }

        if self.acceptance.is_empty() {
            errors.push(FieldError::new(
                "acceptance",
                "deve conter pelo menos 1 critério não vazio",
            ));
        } else {
            for (idx, item) in self.acceptance.iter().enumerate() {
                if item.trim().is_empty() {
                    errors.push(FieldError::new(
                        format!("acceptance[{idx}]"),
                        "não pode ser vazio",
                    ));
                }
            }
        }

        if self.allowed_paths.is_empty() {
            errors.push(FieldError::new(
                "allowed_paths",
                "deve conter pelo menos 1 padrão glob válido",
            ));
        } else {
            for (idx, pattern) in self.allowed_paths.iter().enumerate() {
                if pattern.trim().is_empty() {
                    errors.push(FieldError::new(
                        format!("allowed_paths[{idx}]"),
                        "padrão glob não pode ser vazio",
                    ));
                } else if let Err(err) = Glob::new(pattern) {
                    errors.push(FieldError::new(
                        format!("allowed_paths[{idx}]"),
                        format!("glob inválido '{pattern}': {err}"),
                    ));
                }
            }
        }

        if !(1..=10).contains(&self.limits.max_rounds) {
            errors.push(FieldError::new(
                "limits.max_rounds",
                format!(
                    "deve estar entre 1 e 10 (recebido {})",
                    self.limits.max_rounds
                ),
            ));
        }

        if self.limits.max_minutes == 0 {
            errors.push(FieldError::new(
                "limits.max_minutes",
                "deve ser maior que zero",
            ));
        }

        if self.limits.max_total_minutes == 0 {
            errors.push(FieldError::new(
                "limits.max_total_minutes",
                "deve ser maior que zero",
            ));
        }

        if self.limits.max_minutes > self.limits.max_total_minutes {
            errors.push(FieldError::new(
                "limits.max_minutes",
                format!(
                    "deve ser menor ou igual a limits.max_total_minutes ({} > {})",
                    self.limits.max_minutes, self.limits.max_total_minutes
                ),
            ));
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(TaskValidationError::new(errors))
        }
    }
}

/// Estados possíveis de uma task na máquina de estados (§8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskStatus {
    Created,
    Assigned,
    InProgress,
    Submitted,
    Checking,
    Reviewing,
    ChangesRequested,
    Approved,
    Blocked,
    Escalated,
    Cancelled,
}

impl TaskStatus {
    /// Indica se o estado é terminal (`APPROVED` ou `CANCELLED`).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Approved | Self::Cancelled)
    }
}

/// Conteúdo de evento vindo de fora do Core, ainda sem `source`, `id` e `ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EventDraft {
    pub subject: Subject,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub run_id: Option<RunId>,
    #[serde(default)]
    pub task_id: Option<TaskId>,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default)]
    pub correlation_id: Option<EventId>,
    #[serde(default)]
    pub causation_id: Option<EventId>,
    #[serde(default)]
    pub depth: u32,
    #[serde(default)]
    pub payload: serde_json::Value,
}

/// Construtor fluente para criar um `EventDraft` e carimbá-lo com o `source` do Core.
#[derive(Debug, Clone)]
pub struct EventBuilder {
    draft: EventDraft,
}

impl EventBuilder {
    /// Inicia a construção de um evento com subject e tipo.
    #[must_use]
    pub fn new(subject: Subject, event_type: impl Into<String>) -> Self {
        Self {
            draft: EventDraft {
                subject,
                event_type: event_type.into(),
                run_id: None,
                task_id: None,
                round: None,
                correlation_id: None,
                causation_id: None,
                depth: 0,
                payload: serde_json::Value::Null,
            },
        }
    }

    /// Define o `run_id`.
    #[must_use]
    pub fn run_id(mut self, run_id: RunId) -> Self {
        self.draft.run_id = Some(run_id);
        self
    }

    /// Define o `task_id`.
    #[must_use]
    pub fn task_id(mut self, task_id: TaskId) -> Self {
        self.draft.task_id = Some(task_id);
        self
    }

    /// Define a rodada.
    #[must_use]
    pub fn round(mut self, round: u32) -> Self {
        self.draft.round = Some(round);
        self
    }

    /// Define o `correlation_id`.
    #[must_use]
    pub fn correlation_id(mut self, correlation_id: EventId) -> Self {
        self.draft.correlation_id = Some(correlation_id);
        self
    }

    /// Define o `causation_id`.
    #[must_use]
    pub fn causation_id(mut self, causation_id: EventId) -> Self {
        self.draft.causation_id = Some(causation_id);
        self
    }

    /// Define a profundidade causal.
    #[must_use]
    pub fn depth(mut self, depth: u32) -> Self {
        self.draft.depth = depth;
        self
    }

    /// Define o payload JSON.
    #[must_use]
    pub fn payload(mut self, payload: serde_json::Value) -> Self {
        self.draft.payload = payload;
        self
    }

    /// Retorna o rascunho sem carimbo do Core.
    #[must_use]
    pub fn into_draft(self) -> EventDraft {
        self.draft
    }

    /// Carimba o evento com `source`, `id` e `ts` atribuídos pelo Core.
    #[must_use]
    pub fn build_with_source(self, source: Participant, id: EventId, ts: DateTime<Utc>) -> Event {
        Event::stamp(self.draft, source, id, ts)
    }
}

/// Envelope comum de evento no event bus (§7).
///
/// O campo `source` é preenchido exclusivamente pelo Core (via [`Event::stamp`]
/// ou [`EventBuilder::build_with_source`]).
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: EventId,
    pub subject: Subject,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub run_id: Option<RunId>,
    #[serde(default)]
    pub task_id: Option<TaskId>,
    pub source: Participant,
    #[serde(default)]
    pub round: Option<u32>,
    #[serde(default)]
    pub correlation_id: Option<EventId>,
    #[serde(default)]
    pub causation_id: Option<EventId>,
    #[serde(default)]
    pub depth: u32,
    pub ts: DateTime<Utc>,
    #[serde(default)]
    pub payload: serde_json::Value,
}

impl Event {
    /// Carimba um [`EventDraft`] com a identidade (`source`), `id` e timestamp UTC definidos pelo Core.
    #[must_use]
    pub fn stamp(draft: EventDraft, source: Participant, id: EventId, ts: DateTime<Utc>) -> Self {
        Self {
            id,
            subject: draft.subject,
            event_type: draft.event_type,
            run_id: draft.run_id,
            task_id: draft.task_id,
            source,
            round: draft.round,
            correlation_id: draft.correlation_id,
            causation_id: draft.causation_id,
            depth: draft.depth,
            ts,
            payload: draft.payload,
        }
    }

    /// Inicia um [`EventBuilder`].
    #[must_use]
    pub fn builder(subject: Subject, event_type: impl Into<String>) -> EventBuilder {
        EventBuilder::new(subject, event_type)
    }
}

/// Tipo de mensagem trocada em `msgs.*` e `topics.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Question,
    Answer,
    Info,
    Progress,
    Artifact,
}

/// Referências opcionais associadas a uma mensagem.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageRefs {
    #[serde(default)]
    pub task_id: Option<TaskId>,
    #[serde(default)]
    pub files: Vec<String>,
}

/// Payload de mensagens diretas e tópicos (§7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub kind: MessageKind,
    pub to: Participant,
    pub body: String,
    #[serde(default)]
    pub refs: Option<MessageRefs>,
    #[serde(default)]
    pub expects_reply: bool,
}

/// Resultado geral da revisão de uma entrega.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Approved,
    ChangesRequested,
}

/// Severidade de um apontamento de revisão.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

/// Item individual de um [`Verdict`], ancorado em um critério de aceite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerdictItem {
    #[serde(default)]
    pub file: Option<String>,
    pub issue: String,
    pub severity: Severity,
    pub acceptance_ref: u32,
    #[serde(default)]
    pub suggestion: Option<String>,
}

/// Saída estruturada do revisor (§7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Verdict {
    pub verdict: VerdictKind,
    pub summary: String,
    #[serde(default)]
    pub items: Vec<VerdictItem>,
}

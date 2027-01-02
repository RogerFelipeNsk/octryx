//! Serviço determinístico do Core (único escritor de estado).

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures::stream::BoxStream;
use octryx_bus::{Clock, EventBus, SequencedEvent, StateUpdate, SystemClock};
use octryx_core::api::{TaskChecksPayload, TaskGuardrailPayload, TaskVerdictPayload};
use octryx_core::{
    Event, EventBuilder, EventId, FieldError, Participant, RunId, Subject, SubjectFilter, Task,
    TaskId, TaskState, TaskStatus, TaskValidationError, transition,
};
use tracing::warn;

use crate::error::CoreServiceError;

/// Núcleo determinístico de comandos e consultas sobre tasks e eventos.
#[derive(Clone)]
pub struct CoreService {
    bus: Arc<dyn EventBus>,
    clock: Arc<dyn Clock>,
    data_dir: Option<PathBuf>,
}

impl CoreService {
    /// Cria um `CoreService` com `SystemClock`.
    #[must_use]
    pub fn new(bus: Arc<dyn EventBus>) -> Self {
        Self::with_clock(bus, Arc::new(SystemClock))
    }

    /// Cria um `CoreService` com `Clock` explícito.
    #[must_use]
    pub fn with_clock(bus: Arc<dyn EventBus>, clock: Arc<dyn Clock>) -> Self {
        Self {
            bus,
            clock,
            data_dir: None,
        }
    }

    /// Define `data_dir` opcional para resolver a identidade de projeto autorizada.
    #[must_use]
    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    // Use a origem gravada pelo daemon, nunca um caminho fornecido na tarefa.
    async fn delivery_project(
        &self,
        id: &RunId,
        data_dir: Option<PathBuf>,
        authorize: bool,
    ) -> Result<crate::delivery::ProjectIdentity, CoreServiceError> {
        let filter = SubjectFilter::parse(&format!("runs.{id}.started"))
            .map_err(|e| octryx_bus::BusError::InvalidEvent(e.to_string()))?;
        let events = self.bus.list(&filter, Some(1), 2).await?;
        if let [item] = events.as_slice()
            && item.event.source == Participant::Core
            && item.event.run_id.as_ref() == Some(id)
            && let Ok(start) =
                serde_json::from_value::<crate::runs::RunStartedPayload>(item.event.payload.clone())
            && &start.run_id == id
        {
            return Ok(crate::delivery::resolve_project_identity(
                start.workdir,
                data_dir,
                authorize,
            )
            .await);
        }
        Err(CoreServiceError::Config(format!(
            "projeto da execução {id} indisponível"
        )))
    }

    // IDs de tarefas são únicos e os contratos são imutáveis. Referenciar só
    // tarefas já criadas mantém a ordem topológica entre as execuções.
    async fn validate_delivery(&self, task: &Task) -> Result<(), CoreServiceError> {
        let (Some(plan), Some(run)) = (&task.delivery, &task.run_id) else {
            return Ok(());
        };
        let project = match &plan.id {
            Some(_) => Some(
                self.delivery_project(run, self.data_dir.clone(), true)
                    .await?,
            ),
            None => None,
        };
        let mut checked = std::collections::HashSet::new();
        for id in &plan.depends_on {
            let dependency = self.get_task(id).await?;
            let incompatible = || {
                CoreServiceError::ValidationFailed(TaskValidationError::new(vec![FieldError::new(
                    "delivery.depends_on",
                    format!("dependência {id} fora do projeto ou da entrega"),
                )]))
            };
            let owner = dependency.run_id.as_ref().ok_or_else(incompatible)?;
            if !dependency
                .contract
                .as_ref()
                .is_some_and(|dep| task.shares_delivery(dep))
            {
                return Err(incompatible());
            }
            if owner != run && checked.insert(owner.clone()) {
                let dep_data_dir = project
                    .as_ref()
                    .filter(|p| p.linked_id.is_some())
                    .and_then(|_| self.data_dir.clone());
                let dep_project = self.delivery_project(owner, dep_data_dir, false).await?;
                if !project
                    .as_ref()
                    .is_some_and(|current| crate::delivery::same_project(current, &dep_project))
                {
                    return Err(incompatible());
                }
            }
        }
        Ok(())
    }

    /// Valida o contrato da task, registra pedido (`requests.task.create`) e transição na mesma transação.
    pub async fn create_task(&self, task: Task) -> Result<(TaskId, u64), CoreServiceError> {
        self.create_task_from(task, Participant::Human).await
    }

    /// Variante explícita permitindo informar o solicitante do pedido (`requests.task.create`).
    pub async fn create_task_from(
        &self,
        task: Task,
        requester: Participant,
    ) -> Result<(TaskId, u64), CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();
        let task_id = task.id.clone();
        let run_id = task.run_id.clone();
        if let Err(err) = task.validate() {
            let service_err = CoreServiceError::ValidationFailed(err);
            self.record_rejected_request(
                "task.create",
                req_id,
                now,
                requester,
                Some(task_id),
                run_id,
                "validation",
                &service_err.to_string(),
                serde_json::json!({}),
            )
            .await;
            return Err(service_err);
        }

        self.validate_delivery(&task).await?;

        let initial_state = TaskState::create(task.clone(), &Participant::Core, now)?;
        let req_event = build_request_event(
            "task.create",
            "requested",
            req_id,
            now,
            requester.clone(),
            Some(task_id.clone()),
            run_id.clone(),
            serde_json::json!({
                "accepted": true,
                "task_id": task_id,
                "task": task,
            }),
        )?;

        let subject = Subject::task(&task_id, "created").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let mut builder =
            EventBuilder::new(subject, "created")
                .task_id(task_id.clone())
                .round(initial_state.round)
                .causation_id(req_id)
                .payload(serde_json::to_value(&task).map_err(|err| {
                    CoreServiceError::Bus(octryx_bus::BusError::Serialization(err))
                })?);
        if let Some(ref r_id) = run_id {
            builder = builder.run_id(r_id.clone());
        }
        let transition_event = builder.build_with_source(Participant::Core, EventId::new(), now);

        match self
            .bus
            .transaction(
                vec![StateUpdate {
                    task_id: task_id.clone(),
                    expected_revision: 0,
                    new_state: initial_state,
                }],
                vec![req_event, transition_event],
            )
            .await
        {
            Ok(tx_res) => {
                let seq = tx_res.published.last().map_or(0, |p| p.seq);
                Ok((task_id, seq))
            }
            Err(bus_err) => {
                let service_err = CoreServiceError::from(bus_err);
                let kind = if matches!(service_err, CoreServiceError::CasConflict(_)) {
                    "cas_conflict"
                } else {
                    "bus"
                };
                self.record_rejected_request(
                    "task.create",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    run_id,
                    kind,
                    &service_err.to_string(),
                    serde_json::json!({}),
                )
                .await;
                Err(service_err)
            }
        }
    }

    /// Transiciona uma task de `CREATED` para `ASSIGNED` com CAS, registrando `requests.task.assign` na mesma transação.
    pub async fn assign_task(
        &self,
        task_id: TaskId,
        assignee: Participant,
    ) -> Result<(u64, u64), CoreServiceError> {
        self.assign_task_from(task_id, assignee, Participant::Human, None)
            .await
    }

    /// Variante explícita permitindo informar o solicitante do pedido (`requests.task.assign`) e o
    /// commit de onde partiu o worktree criado para a task.
    pub async fn assign_task_from(
        &self,
        task_id: TaskId,
        assignee: Participant,
        requester: Participant,
        base_commit: Option<String>,
    ) -> Result<(u64, u64), CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();

        let Some(current) = self.bus.get_task_state(&task_id).await? else {
            let service_err = CoreServiceError::NotFound(task_id.clone());
            self.record_rejected_request(
                "task.assign",
                req_id,
                now,
                requester,
                Some(task_id),
                None,
                "not_found",
                &service_err.to_string(),
                serde_json::json!({ "assignee": assignee }),
            )
            .await;
            return Err(service_err);
        };

        let mut next = match current.assign(assignee.clone(), &Participant::Core, now) {
            Ok(next) => next,
            Err(err) => {
                let service_err = CoreServiceError::InvalidTransition(err);
                self.record_rejected_request(
                    "task.assign",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    current.run_id.clone(),
                    "invalid_transition",
                    &service_err.to_string(),
                    serde_json::json!({ "assignee": assignee }),
                )
                .await;
                return Err(service_err);
            }
        };

        let req_event = build_request_event(
            "task.assign",
            "requested",
            req_id,
            now,
            requester.clone(),
            Some(task_id.clone()),
            next.run_id.clone(),
            serde_json::json!({
                "accepted": true,
                "task_id": task_id,
                "assignee": assignee,
            }),
        )?;

        let subject = Subject::task(&task_id, "assigned").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let mut payload = serde_json::json!({ "assignee": assignee });
        if let Some(base_commit) = base_commit {
            payload["base_commit"] = base_commit.clone().into();
            next.base_commit = Some(base_commit);
        }
        let mut builder = EventBuilder::new(subject, "assigned")
            .task_id(task_id.clone())
            .round(next.round)
            .causation_id(req_id)
            .payload(payload);
        if let Some(ref run_id) = next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let transition_event = builder.build_with_source(Participant::Core, EventId::new(), now);

        let new_revision = next.revision;
        let run_id = next.run_id.clone();
        match self
            .bus
            .transaction(
                vec![StateUpdate {
                    task_id: task_id.clone(),
                    expected_revision: current.revision,
                    new_state: next,
                }],
                vec![req_event, transition_event],
            )
            .await
        {
            Ok(tx_res) => {
                let seq = tx_res.published.last().map_or(0, |p| p.seq);
                Ok((new_revision, seq))
            }
            Err(bus_err) => {
                let service_err = CoreServiceError::from(bus_err);
                let kind = if matches!(service_err, CoreServiceError::CasConflict(_)) {
                    "cas_conflict"
                } else {
                    "bus"
                };
                self.record_rejected_request(
                    "task.assign",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    run_id,
                    kind,
                    &service_err.to_string(),
                    serde_json::json!({ "assignee": assignee }),
                )
                .await;
                Err(service_err)
            }
        }
    }

    /// Reatribui uma task em andamento depois que o worker anterior saiu. `base_commit` só vem
    /// quando um worktree novo foi criado; sem ele, vale a base já registrada.
    pub async fn reassign_task_from(
        &self,
        task_id: TaskId,
        from: Participant,
        to: Participant,
        requester: Participant,
        base_commit: Option<String>,
    ) -> Result<(u64, u64), CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();
        let Some(current) = self.bus.get_task_state(&task_id).await? else {
            let service_err = CoreServiceError::NotFound(task_id.clone());
            self.record_rejected_request(
                "task.assign",
                req_id,
                now,
                requester,
                Some(task_id),
                None,
                "not_found",
                &service_err.to_string(),
                serde_json::json!({ "from": from, "to": to }),
            )
            .await;
            return Err(service_err);
        };

        let mut next = match current.reassign(&from, to.clone(), &Participant::Core, now) {
            Ok(next) => next,
            Err(err) => {
                let service_err = CoreServiceError::InvalidTransition(err);
                self.record_rejected_request(
                    "task.assign",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    current.run_id.clone(),
                    "invalid_transition",
                    &service_err.to_string(),
                    serde_json::json!({ "from": from, "to": to }),
                )
                .await;
                return Err(service_err);
            }
        };

        let req_event = build_request_event(
            "task.assign",
            "requested",
            req_id,
            now,
            requester.clone(),
            Some(task_id.clone()),
            next.run_id.clone(),
            serde_json::json!({
                "accepted": true,
                "task_id": task_id,
                "from": from,
                "to": to,
            }),
        )?;
        let subject = Subject::task(&task_id, "reassigned").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let mut payload = serde_json::json!({ "from": from, "to": to });
        if let Some(base_commit) = base_commit {
            payload["base_commit"] = base_commit.clone().into();
            next.base_commit = Some(base_commit);
        }
        let mut transition_event = EventBuilder::new(subject, "reassigned")
            .task_id(task_id.clone())
            .round(next.round)
            .causation_id(req_id)
            .payload(payload);
        if let Some(ref run_id) = next.run_id {
            transition_event = transition_event.run_id(run_id.clone());
        }
        let transition_event =
            transition_event.build_with_source(Participant::Core, EventId::new(), now);
        let new_revision = next.revision;
        let run_id = next.run_id.clone();
        match self
            .bus
            .transaction(
                vec![StateUpdate {
                    task_id: task_id.clone(),
                    expected_revision: current.revision,
                    new_state: next,
                }],
                vec![req_event, transition_event],
            )
            .await
        {
            Ok(tx_res) => {
                let seq = tx_res.published.last().map_or(0, |published| published.seq);
                Ok((new_revision, seq))
            }
            Err(bus_err) => {
                let service_err = CoreServiceError::from(bus_err);
                let kind = if matches!(service_err, CoreServiceError::CasConflict(_)) {
                    "cas_conflict"
                } else {
                    "bus"
                };
                self.record_rejected_request(
                    "task.assign",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    run_id,
                    kind,
                    &service_err.to_string(),
                    serde_json::json!({ "from": from, "to": to }),
                )
                .await;
                Err(service_err)
            }
        }
    }

    /// Registra uma recusa de `agent.spawn` como pedido `task.assign`.
    pub(crate) async fn audit_task_assign_rejected(
        &self,
        task_id: &TaskId,
        requester: Participant,
        reason: &str,
    ) {
        let run_id = self
            .bus
            .get_task_state(task_id)
            .await
            .ok()
            .flatten()
            .and_then(|state| state.run_id);
        self.record_rejected_request(
            "task.assign",
            EventId::new(),
            self.clock.now(),
            requester,
            Some(task_id.clone()),
            run_id,
            "worker_alive",
            reason,
            serde_json::json!({}),
        )
        .await;
    }

    /// Atualiza `base_commit` de uma task sem alterar status nem rodada, publicando
    /// `tasks.<id>.base_updated` com a base anterior, a nova e quem pediu.
    pub async fn update_task_base(
        &self,
        task_id: TaskId,
        base_commit: String,
        base_ref: String,
        requester: Participant,
    ) -> Result<(TaskState, Option<String>, u64), CoreServiceError> {
        let now = self.clock.now();
        let current = self.get_task(&task_id).await?;
        let previous_base = current.base_commit.clone();
        let next = current.update_base(base_commit.clone(), &Participant::Core, now)?;

        let subject = Subject::task(&task_id, "base_updated").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let payload = serde_json::json!({
            "previous_base_commit": previous_base,
            "base_commit": base_commit,
            "base_ref": base_ref,
            "requested_by": requester,
        });
        let mut builder = EventBuilder::new(subject, "base_updated")
            .task_id(task_id.clone())
            .round(next.round)
            .payload(payload);
        if let Some(ref run_id) = next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let event = builder.build_with_source(Participant::Core, EventId::new(), now);

        let tx_res = self
            .bus
            .transaction(
                vec![StateUpdate {
                    task_id,
                    expected_revision: current.revision,
                    new_state: next.clone(),
                }],
                vec![event],
            )
            .await?;
        let seq = tx_res.published.last().map_or(0, |published| published.seq);
        Ok((next, previous_base, seq))
    }

    /// Cancela uma task usando o ator `human` (decisão E12/D22), registrando `requests.task.cancel`.
    pub async fn cancel_task(
        &self,
        task_id: TaskId,
        reason: Option<String>,
    ) -> Result<(u64, u64), CoreServiceError> {
        self.cancel_task_from(task_id, reason, Participant::Human)
            .await
    }

    /// Reabre uma task bloqueada por decisão humana, iniciando uma nova época de guardrails.
    pub async fn resume_task(
        &self,
        task_id: TaskId,
        reason: Option<String>,
    ) -> Result<(u64, u64), CoreServiceError> {
        self.resume_task_to(task_id, reason, TaskStatus::InProgress)
            .await
    }

    /// Retoma apenas os checks e a revisão após decisão humana.
    pub async fn resume_task_checks(
        &self,
        task_id: TaskId,
        reason: Option<String>,
    ) -> Result<(u64, u64), CoreServiceError> {
        self.resume_task_to(task_id, reason, TaskStatus::Checking)
            .await
    }

    /// Retoma apenas a revisão após decisão humana.
    pub async fn resume_task_review(
        &self,
        task_id: TaskId,
        reason: Option<String>,
    ) -> Result<(u64, u64), CoreServiceError> {
        self.resume_task_to(task_id, reason, TaskStatus::Reviewing)
            .await
    }

    async fn resume_task_to(
        &self,
        task_id: TaskId,
        reason: Option<String>,
        target: TaskStatus,
    ) -> Result<(u64, u64), CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();
        let requester = Participant::Human;
        let Some(current) = self.bus.get_task_state(&task_id).await? else {
            let err = CoreServiceError::NotFound(task_id.clone());
            self.record_rejected_request(
                "task.resume",
                req_id,
                now,
                requester,
                Some(task_id),
                None,
                "not_found",
                &err.to_string(),
                serde_json::json!({"reason": reason}),
            )
            .await;
            return Err(err);
        };
        let next = match transition(&current, target, &requester, now) {
            Ok(next) => next,
            Err(err) => {
                let service_err = CoreServiceError::InvalidTransition(err);
                self.record_rejected_request(
                    "task.resume",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    current.run_id.clone(),
                    "invalid_transition",
                    &service_err.to_string(),
                    serde_json::json!({"reason": reason, "current_status": current.status}),
                )
                .await;
                return Err(service_err);
            }
        };
        let req_event = build_request_event(
            "task.resume",
            "requested",
            req_id,
            now,
            requester.clone(),
            Some(task_id.clone()),
            next.run_id.clone(),
            serde_json::json!({"accepted": true, "task_id": task_id, "reason": reason}),
        )?;
        let (event_type, payload) =
            if matches!(target, TaskStatus::Reviewing | TaskStatus::Checking) {
                let events = self.list_task_events(&task_id).await?;
                let commit = events
                    .iter()
                    .rev()
                    .find(|event| event.event_type == "submitted")
                    .and_then(|event| event.payload.get("commit"))
                    .cloned();
                let event_type = if target == TaskStatus::Checking {
                    "checks_resumed"
                } else {
                    "review_resumed"
                };
                (
                    event_type,
                    serde_json::json!({"reason": reason, "commit": commit}),
                )
            } else {
                ("resumed", serde_json::json!({"reason": reason}))
            };
        let subject = Subject::task(&task_id, event_type).map_err(|e| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(e.to_string()))
        })?;
        let mut builder = EventBuilder::new(subject, event_type)
            .task_id(task_id.clone())
            .round(next.round)
            .causation_id(req_id)
            .payload(payload);
        if let Some(run_id) = &next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let event = builder.build_with_source(requester, EventId::new(), now);
        let revision = next.revision;
        let tx = self
            .bus
            .transaction(
                vec![StateUpdate {
                    task_id: task_id.clone(),
                    expected_revision: current.revision,
                    new_state: next,
                }],
                vec![req_event, event],
            )
            .await?;
        Ok((revision, tx.published.last().map_or(0, |e| e.seq)))
    }

    /// Variante explícita permitindo informar o solicitante do pedido (`requests.task.cancel`).
    pub async fn cancel_task_from(
        &self,
        task_id: TaskId,
        reason: Option<String>,
        requester: Participant,
    ) -> Result<(u64, u64), CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();

        let Some(current) = self.bus.get_task_state(&task_id).await? else {
            let service_err = CoreServiceError::NotFound(task_id.clone());
            self.record_rejected_request(
                "task.cancel",
                req_id,
                now,
                requester,
                Some(task_id),
                None,
                "not_found",
                &service_err.to_string(),
                serde_json::json!({ "cancel_reason": reason }),
            )
            .await;
            return Err(service_err);
        };

        let next = match transition(&current, TaskStatus::Cancelled, &requester, now) {
            Ok(next) => next,
            Err(err) => {
                let service_err = CoreServiceError::InvalidTransition(err);
                self.record_rejected_request(
                    "task.cancel",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    current.run_id.clone(),
                    "invalid_transition",
                    &service_err.to_string(),
                    serde_json::json!({ "cancel_reason": reason }),
                )
                .await;
                return Err(service_err);
            }
        };

        let req_event = build_request_event(
            "task.cancel",
            "requested",
            req_id,
            now,
            requester.clone(),
            Some(task_id.clone()),
            next.run_id.clone(),
            serde_json::json!({
                "accepted": true,
                "task_id": task_id,
                "reason": reason,
            }),
        )?;

        let subject = Subject::task(&task_id, "cancelled").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let payload = match &reason {
            Some(r) => serde_json::json!({ "reason": r }),
            None => serde_json::json!({}),
        };
        let mut builder = EventBuilder::new(subject, "cancelled")
            .task_id(task_id.clone())
            .round(next.round)
            .causation_id(req_id)
            .payload(payload);
        if let Some(ref run_id) = next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let transition_event = builder.build_with_source(requester.clone(), EventId::new(), now);

        let new_revision = next.revision;
        let run_id = next.run_id.clone();
        match self
            .bus
            .transaction(
                vec![StateUpdate {
                    task_id: task_id.clone(),
                    expected_revision: current.revision,
                    new_state: next,
                }],
                vec![req_event, transition_event],
            )
            .await
        {
            Ok(tx_res) => {
                let seq = tx_res.published.last().map_or(0, |p| p.seq);
                Ok((new_revision, seq))
            }
            Err(bus_err) => {
                let service_err = CoreServiceError::from(bus_err);
                let kind = if matches!(service_err, CoreServiceError::CasConflict(_)) {
                    "cas_conflict"
                } else {
                    "bus"
                };
                self.record_rejected_request(
                    "task.cancel",
                    req_id,
                    now,
                    requester,
                    Some(task_id),
                    run_id,
                    kind,
                    &service_err.to_string(),
                    serde_json::json!({ "cancel_reason": reason }),
                )
                .await;
                Err(service_err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_rejected_request(
        &self,
        action: &str,
        req_id: EventId,
        now: DateTime<Utc>,
        requester: Participant,
        task_id: Option<TaskId>,
        run_id: Option<RunId>,
        error_kind: &str,
        reason: &str,
        extra: serde_json::Value,
    ) {
        let mut payload = match extra {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        payload.insert("accepted".to_string(), serde_json::Value::Bool(false));
        payload.insert(
            "error_kind".to_string(),
            serde_json::Value::String(error_kind.to_string()),
        );
        payload.insert(
            "reason".to_string(),
            serde_json::Value::String(reason.to_string()),
        );
        if let Some(ref tid) = task_id {
            payload.insert(
                "task_id".to_string(),
                serde_json::Value::String(tid.to_string()),
            );
        }

        match build_request_event(
            action,
            "rejected",
            req_id,
            now,
            requester,
            task_id,
            run_id,
            serde_json::Value::Object(payload),
        ) {
            Ok(ev) => {
                if let Err(err) = self.bus.publish(ev).await {
                    warn!(action, error = %err, "falha ao registrar pedido recusado no bus");
                }
            }
            Err(err) => {
                warn!(action, error = %err, "falha ao construir evento de pedido recusado");
            }
        }
    }

    /// Consulta o estado atual projetado de uma task.
    pub async fn get_task(&self, task_id: &TaskId) -> Result<TaskState, CoreServiceError> {
        self.bus
            .get_task_state(task_id)
            .await?
            .ok_or_else(|| CoreServiceError::NotFound(task_id.clone()))
    }

    pub(crate) async fn permission_report(&self) -> Result<serde_json::Value, CoreServiceError> {
        let tip = self.bus.latest_sequence().await?;
        let mut next = tip.saturating_sub(1999).max(1);
        let filter = SubjectFilter::parse(">").expect("filtro global");
        let mut counts = std::collections::BTreeMap::new();
        let mut scanned = 0;
        while next <= tip {
            let page = self.bus.list(&filter, Some(next), 64).await?;
            if page.is_empty() {
                break;
            }
            let start = next;
            for item in page {
                if item.seq > tip {
                    break;
                }
                next = item.seq + 1;
                scanned += 1;
                if let Some(kind) =
                    permission_signal(item.event.subject.as_str(), &item.event.payload)
                {
                    *counts.entry(kind).or_insert(0_u64) += 1;
                }
            }
            if start == next {
                break;
            }
        }
        Ok(serde_json::json!({"events_scanned":scanned,"through_seq":tip,"signals":counts}))
    }

    /// Lista eventos paginados por filtro de subject.
    pub async fn list_events(
        &self,
        filter: &SubjectFilter,
        from_seq: Option<u64>,
        limit: usize,
    ) -> Result<Vec<Event>, CoreServiceError> {
        let items = self.bus.list(filter, from_seq, limit).await?;
        Ok(items.into_iter().map(|s| s.event).collect())
    }

    /// Abre assinatura ao vivo (com backfill opcional) de eventos que casam com `filter`.
    pub async fn subscribe_events(
        &self,
        filter: SubjectFilter,
        from_seq: Option<u64>,
    ) -> Result<BoxStream<'static, Result<SequencedEvent, octryx_bus::BusError>>, CoreServiceError>
    {
        Ok(self.bus.subscribe(filter, from_seq).await?)
    }

    /// Transiciona `ASSIGNED -> IN_PROGRESS` (`tasks.<id>.started`, rodada 1).
    pub async fn start_task(
        &self,
        task_id: TaskId,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        self.apply_core_transition(
            task_id,
            TaskStatus::InProgress,
            "started",
            causation_id,
            serde_json::json!({}),
            |_| {},
        )
        .await
    }

    /// Registra `requests.task.signal` (`submitted`) pelo worker e transiciona `IN_PROGRESS -> SUBMITTED`.
    pub async fn submit_task(
        &self,
        task_id: TaskId,
        worker: Participant,
        commit: String,
        summary: Option<String>,
    ) -> Result<(TaskState, EventId), CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();
        let current = self.get_task(&task_id).await?;
        let next = match transition(&current, TaskStatus::Submitted, &Participant::Core, now) {
            Ok(next) => next,
            Err(err) => {
                let service_err = CoreServiceError::InvalidTransition(err);
                self.record_rejected_request(
                    "task.signal",
                    req_id,
                    now,
                    worker,
                    Some(task_id),
                    current.run_id.clone(),
                    "invalid_transition",
                    &service_err.to_string(),
                    serde_json::json!({ "kind": "submitted", "commit": commit }),
                )
                .await;
                return Err(service_err);
            }
        };

        let req_payload = serde_json::json!({
            "accepted": true,
            "kind": "submitted",
            "task_id": task_id,
            "commit": commit,
            "summary": summary,
        });
        let req_event = build_request_event(
            "task.signal",
            "submitted",
            req_id,
            now,
            worker,
            Some(task_id.clone()),
            next.run_id.clone(),
            req_payload,
        )?;

        let subject = Subject::task(&task_id, "submitted").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let mut builder = EventBuilder::new(subject, "submitted")
            .task_id(task_id.clone())
            .round(next.round)
            .causation_id(req_id)
            .payload(serde_json::json!({
                "commit": commit,
                "summary": summary,
            }));
        if let Some(ref run_id) = next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let transition_event = builder.build_with_source(Participant::Core, EventId::new(), now);
        let transition_event_id = transition_event.id;

        self.bus
            .transaction(
                vec![StateUpdate {
                    task_id,
                    expected_revision: current.revision,
                    new_state: next.clone(),
                }],
                vec![req_event, transition_event],
            )
            .await?;

        Ok((next, transition_event_id))
    }

    /// Transiciona `SUBMITTED -> CHECKING` (`tasks.<id>.checking`).
    pub async fn begin_checking(
        &self,
        task_id: TaskId,
        commit: &str,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        self.apply_core_transition(
            task_id,
            TaskStatus::Checking,
            "checking",
            causation_id,
            serde_json::json!({ "commit": commit }),
            |_| {},
        )
        .await
    }

    /// Transiciona `SUBMITTED -> IN_PROGRESS` (`tasks.<id>.returned`): o humano negou a entrega
    /// que alterava config de agente. A rodada não muda.
    pub async fn return_task_to_worker(
        &self,
        task_id: TaskId,
        note: Option<&str>,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        self.apply_core_transition(
            task_id,
            TaskStatus::InProgress,
            "returned",
            causation_id,
            serde_json::json!({ "reason": "protected_paths", "note": note }),
            |_| {},
        )
        .await
    }

    /// Transiciona `CHECKING -> REVIEWING` (`tasks.<id>.checks.passed`) e grava `last_diff_hash`.
    pub async fn record_checks_passed(
        &self,
        task_id: TaskId,
        payload: &TaskChecksPayload,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        self.record_verified_checks(task_id, payload, causation_id, None)
            .await
    }

    pub(crate) async fn record_verified_checks(
        &self,
        task_id: TaskId,
        payload: &TaskChecksPayload,
        causation_id: Option<EventId>,
        inputs: Option<String>,
    ) -> Result<TaskState, CoreServiceError> {
        let diff_hash = payload.diff_hash.clone();
        let mut val = serde_json::to_value(payload)
            .map_err(|err| CoreServiceError::Bus(octryx_bus::BusError::Serialization(err)))?;
        if let Some(inputs) = inputs {
            val["inputs_sha256"] = inputs.into();
        }
        self.apply_core_transition(
            task_id,
            TaskStatus::Reviewing,
            "checks.passed",
            causation_id,
            val,
            move |next| {
                next.last_diff_hash = Some(diff_hash);
                next.last_failure_sig = None;
            },
        )
        .await
    }

    /// Transiciona `CHECKING -> CHANGES_REQUESTED` (`tasks.<id>.checks.failed`) e grava hashes.
    pub async fn record_checks_failed(
        &self,
        task_id: TaskId,
        payload: &TaskChecksPayload,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        let diff_hash = payload.diff_hash.clone();
        let failure_sig = payload.failure_signature.clone();
        let val = serde_json::to_value(payload)
            .map_err(|err| CoreServiceError::Bus(octryx_bus::BusError::Serialization(err)))?;
        self.apply_core_transition(
            task_id,
            TaskStatus::ChangesRequested,
            "checks.failed",
            causation_id,
            val,
            move |next| {
                next.last_diff_hash = Some(diff_hash);
                next.last_failure_sig = failure_sig;
            },
        )
        .await
    }

    /// Transiciona `CHANGES_REQUESTED -> IN_PROGRESS` (`tasks.<id>.resumed`, `round + 1`).
    pub async fn resume_task_from_changes(
        &self,
        task_id: TaskId,
        reason: &str,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        self.apply_core_transition(
            task_id,
            TaskStatus::InProgress,
            "resumed",
            causation_id,
            serde_json::json!({ "reason": reason }),
            |_| {},
        )
        .await
    }

    /// Transiciona `REVIEWING -> APPROVED` (`tasks.<id>.approved`).
    pub async fn record_verdict_approved(
        &self,
        task_id: TaskId,
        payload: &TaskVerdictPayload,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        let val = serde_json::to_value(payload)
            .map_err(|err| CoreServiceError::Bus(octryx_bus::BusError::Serialization(err)))?;
        self.apply_core_transition(
            task_id,
            TaskStatus::Approved,
            "approved",
            causation_id,
            val,
            |_| {},
        )
        .await
    }

    /// Transiciona `REVIEWING -> CHANGES_REQUESTED` (`tasks.<id>.changes_requested`).
    pub async fn record_verdict_changes_requested(
        &self,
        task_id: TaskId,
        payload: &TaskVerdictPayload,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        let val = serde_json::to_value(payload)
            .map_err(|err| CoreServiceError::Bus(octryx_bus::BusError::Serialization(err)))?;
        self.apply_core_transition(
            task_id,
            TaskStatus::ChangesRequested,
            "changes_requested",
            causation_id,
            val,
            |_| {},
        )
        .await
    }

    /// Transiciona uma task para `ESCALATED` (`tasks.<id>.escalated`) por disparo de guardrail.
    pub async fn escalate_task(
        &self,
        task_id: TaskId,
        payload: &TaskGuardrailPayload,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        let val = serde_json::to_value(payload)
            .map_err(|err| CoreServiceError::Bus(octryx_bus::BusError::Serialization(err)))?;
        self.apply_core_transition(
            task_id,
            TaskStatus::Escalated,
            "escalated",
            causation_id,
            val,
            |_| {},
        )
        .await
    }

    /// Transiciona `IN_PROGRESS -> BLOCKED` (`tasks.<id>.blocked`) por guardrail (ex.: `round_timeout`, `stop_all`).
    pub async fn block_task_with_guardrail(
        &self,
        task_id: TaskId,
        payload: &TaskGuardrailPayload,
        causation_id: Option<EventId>,
    ) -> Result<TaskState, CoreServiceError> {
        let val = serde_json::to_value(payload)
            .map_err(|err| CoreServiceError::Bus(octryx_bus::BusError::Serialization(err)))?;
        self.apply_core_transition(
            task_id,
            TaskStatus::Blocked,
            "blocked",
            causation_id,
            val,
            |_| {},
        )
        .await
    }

    /// Lista todos os eventos `tasks.<id>.*` em ordem cronológica (paginado).
    pub async fn list_task_events(&self, task_id: &TaskId) -> Result<Vec<Event>, CoreServiceError> {
        let filter = SubjectFilter::parse(&format!("tasks.{task_id}.>")).map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        self.list_all_by_filter(&filter).await
    }

    /// Lista todos os `TaskId`s já criados no log de eventos.
    pub async fn list_all_task_ids(&self) -> Result<Vec<TaskId>, CoreServiceError> {
        let filter = SubjectFilter::parse("tasks.*.created").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let events = self.list_all_by_filter(&filter).await?;
        Ok(events.into_iter().filter_map(|ev| ev.task_id).collect())
    }

    async fn list_all_by_filter(
        &self,
        filter: &SubjectFilter,
    ) -> Result<Vec<Event>, CoreServiceError> {
        const PAGE_SIZE: usize = 512;
        let mut events = Vec::new();
        let mut next_seq = Some(1_u64);
        loop {
            let batch = self.bus.list(filter, next_seq, PAGE_SIZE).await?;
            let count = batch.len();
            let last_seq = batch.last().map(|s| s.seq);
            events.extend(batch.into_iter().map(|s| s.event));
            if count < PAGE_SIZE {
                break;
            }
            next_seq = last_seq.map(|s| s + 1);
        }
        Ok(events)
    }

    /// Registra `requests.task.signal` (`blocked`) pelo worker e transiciona `IN_PROGRESS -> BLOCKED`.
    pub async fn block_task_from_worker(
        &self,
        task_id: TaskId,
        worker: Participant,
        reason: String,
    ) -> Result<TaskState, CoreServiceError> {
        let now = self.clock.now();
        let req_id = EventId::new();
        let current = self.get_task(&task_id).await?;
        let next = match transition(&current, TaskStatus::Blocked, &Participant::Core, now) {
            Ok(next) => next,
            Err(err) => {
                let service_err = CoreServiceError::InvalidTransition(err);
                self.record_rejected_request(
                    "task.signal",
                    req_id,
                    now,
                    worker,
                    Some(task_id),
                    current.run_id.clone(),
                    "invalid_transition",
                    &service_err.to_string(),
                    serde_json::json!({ "kind": "blocked", "reason": reason }),
                )
                .await;
                return Err(service_err);
            }
        };

        let req_event = build_request_event(
            "task.signal",
            "blocked",
            req_id,
            now,
            worker,
            Some(task_id.clone()),
            next.run_id.clone(),
            serde_json::json!({
                "accepted": true,
                "kind": "blocked",
                "task_id": task_id,
                "reason": reason,
            }),
        )?;

        let guard_payload = TaskGuardrailPayload {
            guardrail: "worker_blocked".to_string(),
            reason,
            round: next.round,
        };
        let subject = Subject::task(&task_id, "blocked").map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let mut builder =
            EventBuilder::new(subject, "blocked")
                .task_id(task_id.clone())
                .round(next.round)
                .causation_id(req_id)
                .payload(serde_json::to_value(&guard_payload).map_err(|err| {
                    CoreServiceError::Bus(octryx_bus::BusError::Serialization(err))
                })?);
        if let Some(ref run_id) = next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let transition_event = builder.build_with_source(Participant::Core, EventId::new(), now);

        self.bus
            .transaction(
                vec![StateUpdate {
                    task_id,
                    expected_revision: current.revision,
                    new_state: next.clone(),
                }],
                vec![req_event, transition_event],
            )
            .await?;

        Ok(next)
    }

    async fn apply_core_transition(
        &self,
        task_id: TaskId,
        to: TaskStatus,
        event_type: &str,
        causation_id: Option<EventId>,
        payload: serde_json::Value,
        mutate_state: impl FnOnce(&mut TaskState),
    ) -> Result<TaskState, CoreServiceError> {
        let current = self.get_task(&task_id).await?;
        self.transition_snapshot(current, to, event_type, causation_id, payload, mutate_state)
            .await
    }

    pub(crate) async fn block_exited_worker(
        &self,
        current: TaskState,
        guardrail: &str,
    ) -> Result<TaskState, CoreServiceError> {
        let payload = serde_json::json!({"guardrail":guardrail,"reason":"rodada interrompida sem worker disponível","round":current.round});
        self.transition_snapshot(
            current,
            TaskStatus::Blocked,
            "blocked",
            None,
            payload,
            |_| {},
        )
        .await
    }

    async fn transition_snapshot(
        &self,
        current: TaskState,
        to: TaskStatus,
        event_type: &str,
        causation_id: Option<EventId>,
        payload: serde_json::Value,
        mutate_state: impl FnOnce(&mut TaskState),
    ) -> Result<TaskState, CoreServiceError> {
        let now = self.clock.now();
        let task_id = current.task_id.clone();
        let mut next = transition(&current, to, &Participant::Core, now)?;
        mutate_state(&mut next);

        let subject = Subject::task(&task_id, event_type).map_err(|err| {
            CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
        })?;
        let mut builder = EventBuilder::new(subject, event_type)
            .task_id(task_id.clone())
            .round(next.round)
            .payload(payload);
        if let Some(cid) = causation_id {
            builder = builder.causation_id(cid);
        }
        if let Some(ref run_id) = next.run_id {
            builder = builder.run_id(run_id.clone());
        }
        let event = builder.build_with_source(Participant::Core, EventId::new(), now);

        self.bus
            .transaction(
                vec![StateUpdate {
                    task_id,
                    expected_revision: current.revision,
                    new_state: next.clone(),
                }],
                vec![event],
            )
            .await?;

        Ok(next)
    }
}

#[allow(clippy::too_many_arguments)]
fn build_request_event(
    action: &str,
    event_type: &str,
    req_id: EventId,
    now: DateTime<Utc>,
    requester: Participant,
    task_id: Option<TaskId>,
    run_id: Option<RunId>,
    payload: serde_json::Value,
) -> Result<Event, CoreServiceError> {
    let subject = Subject::request(action).map_err(|err| {
        CoreServiceError::Bus(octryx_bus::BusError::InvalidEvent(err.to_string()))
    })?;
    let mut builder = EventBuilder::new(subject, event_type).payload(payload);
    if let Some(tid) = task_id {
        builder = builder.task_id(tid);
    }
    if let Some(rid) = run_id {
        builder = builder.run_id(rid);
    }
    Ok(builder.build_with_source(requester, req_id, now))
}

// Só chaves fixas atravessam o RPC. Regras, comandos e saídas podem conter segredos.
fn permission_signal(subject: &str, payload: &serde_json::Value) -> Option<&'static str> {
    let (family, rest) = subject.split_once('.')?;
    let (_, kind) = rest.split_once('.')?;
    match (family, kind) {
        ("approvals", "requested") => Some("requested"),
        ("approvals", "expired") => Some("expired"),
        ("approvals", "decided") => Some("decided"),
        ("approvals", "cancelled") => Some("cancelled"),
        ("agents", "turn_failed")
            if octryx_core::api::AgentTurnFailedPayload::claude_keychain_failure(
                payload["harness"].as_str()?,
                payload["detail"].as_str()?,
            ) =>
        {
            Some("claude_keychain")
        }
        ("agents", "hook_failure") => Some("hook_failure"),
        ("agents", "state_changed") => match payload.pointer("/change/detail")?.as_str()? {
            "Kiro aguarda permissão para uma ferramenta" => Some("kiro_prompt"),
            "permissão OSC 7501" => Some("osc_prompt"),
            _ => None,
        },
        ("agents", "command_decision") => match payload.pointer("/decision/action")?.as_str()? {
            "ask" => Some("policy_ask"),
            "deny" => Some(
                match payload
                    .pointer("/decision/rule")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                {
                    "worker_write_scope" => "write_scope",
                    "protected_paths" => "protected_path",
                    rule if rule.contains("git") => "git_policy",
                    _ => "policy_deny",
                },
            ),
            _ => None,
        },
        ("tasks", "checks.failed") => {
            let mut signal = None;
            for result in payload["results"].as_array()? {
                let Some(output) = result["output_tail"].as_str() else {
                    continue;
                };
                for line in output.lines() {
                    let text = line.to_ascii_lowercase();
                    if text.contains("permission denied")
                        || text.contains("operation not permitted")
                    {
                        if text.contains(".git/") {
                            return Some("possible_git_access");
                        }
                        signal = Some("possible_os_access");
                    }
                }
            }
            signal
        }
        _ => None,
    }
}

#[cfg(test)]
mod permission_tests {
    use super::permission_signal;
    use serde_json::json;

    #[test]
    fn classifies_evidence_without_echoing_input() {
        for (subject, payload, signal) in [
            (
                "agents.a.command_decision",
                json!({"decision":{"action":"deny","rule":"worker_write_scope"}}),
                Some("write_scope"),
            ),
            (
                "agents.a.command_decision",
                json!({"decision":{"action":"deny","rule":"secret"}}),
                Some("policy_deny"),
            ),
            (
                "agents.a.state_changed",
                json!({"change":{"detail":"Kiro aguarda permissão para uma ferramenta"}}),
                Some("kiro_prompt"),
            ),
            (
                "agents.a.state_changed",
                json!({"change":{"detail":"secret"}}),
                None,
            ),
            ("approvals.a.expired", json!({}), Some("expired")),
            (
                "tasks.t.checks.failed",
                json!({"results":[{"output_tail":"secret/.git/index.lock Permission denied"}]}),
                Some("possible_git_access"),
            ),
            (
                "tasks.t.checks.failed",
                json!({"results":[{"output_tail":"Operation not permitted"}]}),
                Some("possible_os_access"),
            ),
        ] {
            assert_eq!(permission_signal(subject, &payload), signal);
        }
    }

    #[test]
    fn ignores_irrelevant_events_and_keeps_metadata_private() {
        let marker = "private fixture";

        // Eventos irrelevantes ou sem os campos esperados não geram sinal.
        for (subject, payload) in [
            ("agents.a.output", json!({"data": marker})),
            (
                "agents.a.state_changed",
                json!({"change": {"detail": marker}}),
            ),
            ("agents.a.state_changed", json!({})),
            (
                "agents.a.command_decision",
                json!({"decision": {"action": "allow"}}),
            ),
            ("agents.a.command_decision", json!({"decision": {}})),
            (
                "agents.a.turn_failed",
                json!({"harness": "codex", "detail": "can't save to the Keychain"}),
            ),
            ("agents.a.turn_failed", json!({"harness": "claude-code"})),
            (
                "tasks.t.checks.failed",
                json!({"results": [{"output_tail": marker}]}),
            ),
            ("tasks.t.checks.failed", json!({"results": [{}]})),
            ("tasks.t.checks.failed", json!({})),
            ("tasks.t.created", json!({"title": marker})),
            ("approvals.a.unknown", json!({"summary": marker})),
            ("approvals", json!({})),
            ("agents.a", json!({})),
        ] {
            assert_eq!(permission_signal(subject, &payload), None, "{subject}");
        }

        // Sinais relevantes devolvem apenas chaves fixas, sem repetir o conteúdo do payload.
        let casos = [
            (
                "agents.a.turn_failed",
                json!({"harness": "claude-code", "detail": format!("can't save to the Keychain {marker}")}),
                "claude_keychain",
            ),
            (
                "agents.a.command_decision",
                json!({"decision": {"action": "ask", "rule": marker, "reason": marker}}),
                "policy_ask",
            ),
            (
                "agents.a.command_decision",
                json!({"decision": {"action": "deny", "rule": "git_push", "reason": marker}}),
                "git_policy",
            ),
            (
                "agents.a.command_decision",
                json!({"decision": {"action": "deny", "rule": "protected_paths"}}),
                "protected_path",
            ),
            (
                "agents.a.command_decision",
                json!({"decision": {"action": "deny"}}),
                "policy_deny",
            ),
            (
                "agents.a.hook_failure",
                json!({"error": marker}),
                "hook_failure",
            ),
            (
                "approvals.a.requested",
                json!({"summary": marker}),
                "requested",
            ),
            ("approvals.a.decided", json!({"summary": marker}), "decided"),
            (
                "approvals.a.cancelled",
                json!({"summary": marker}),
                "cancelled",
            ),
            (
                "agents.a.state_changed",
                json!({"change": {"detail": "permissão OSC 7501"}}),
                "osc_prompt",
            ),
        ];
        for (subject, payload, esperado) in casos {
            let sinal = permission_signal(subject, &payload);
            assert_eq!(sinal, Some(esperado), "{subject}");
            let texto = sinal.unwrap();
            assert!(!texto.contains(marker));
        }
    }

    #[test]
    fn git_evidence_must_share_a_line_with_the_error_and_takes_priority() {
        let subject = "tasks.t.checks.failed";
        let mut payload =
            json!({"results":[{"output_tail":"listed .git/index\nother: permission denied"}]});
        assert_eq!(
            permission_signal(subject, &payload),
            Some("possible_os_access")
        );
        payload["results"]
            .as_array_mut()
            .unwrap()
            .push(json!({"output_tail":".git/index.lock: Operation not permitted"}));
        assert_eq!(
            permission_signal(subject, &payload),
            Some("possible_git_access")
        );
    }
}

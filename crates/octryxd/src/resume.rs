//! Runtime instruction delivered after a human reopens a blocked task.

use octryx_bus::BusError;
use octryx_core::{
    EventBuilder, EventId, Message, MessageKind, MessageRefs, Participant, RunId, SessionRole,
    Subject, TaskId,
};

use crate::sessions::{SessionError, SessionService};

impl SessionService {
    /// Envia a instrução runtime da retomada ao worker vivo ou, se não houver, ao lead da run.
    pub async fn notify_task_resumed(
        &self,
        task_id: &TaskId,
        run_id: Option<&RunId>,
        reason: Option<&str>,
    ) -> Result<bool, SessionError> {
        let destination = {
            let entries = self.inner.entries.read().expect("entries rwlock poisoned");
            let matching_workers: Vec<_> = entries
                .values()
                .filter(|entry| {
                    entry.role == SessionRole::Worker
                        && entry
                            .info
                            .lock()
                            .expect("session info mutex poisoned")
                            .task_id
                            .as_ref()
                            == Some(task_id)
                })
                .collect();
            matching_workers
                .iter()
                .find(|entry| !entry.is_exited())
                .map(|entry| (entry.id.clone(), true))
                .or_else(|| {
                    matching_workers
                        .iter()
                        .filter_map(|entry| entry.lead_session_id.as_ref())
                        .find_map(|lead_id| {
                            entries.get(lead_id).and_then(|lead| {
                                (!lead.is_exited()).then(|| (lead.id.clone(), false))
                            })
                        })
                })
                .or_else(|| {
                    entries.values().find_map(|entry| {
                        (entry.role == SessionRole::Lead
                            && !entry.is_exited()
                            && run_id.is_some_and(|rid| entry.run_id.as_ref() == Some(rid)))
                        .then(|| (entry.id.clone(), false))
                    })
                })
        };
        let Some((destination, worker_live)) = destination else {
            return Ok(false);
        };
        let mut body = format!(
            "Task {task_id} reaberta pelo humano: {}. Continue a partir do estado atual do worktree.",
            reason.unwrap_or("sem motivo informado")
        );
        if !worker_live {
            body.push_str(&format!(
                " Para continuar a task, chame spawn_agent com a mesma task: task_id={task_id}."
            ));
        }
        let recipient = Participant::Agent(destination.as_str().to_string());
        let message = Message {
            kind: MessageKind::Info,
            to: recipient.clone(),
            body,
            refs: Some(MessageRefs {
                task_id: Some(task_id.clone()),
                files: Vec::new(),
            }),
            expects_reply: false,
        };
        let subject =
            Subject::msg(&recipient).map_err(|err| SessionError::InvalidParams(err.to_string()))?;
        let event = EventBuilder::new(subject, "message")
            .payload(serde_json::to_value(message).map_err(BusError::Serialization)?)
            .build_with_source(Participant::Core, EventId::new(), self.inner.clock.now());
        self.inner.bus.publish(event).await?;
        Ok(true)
    }
}

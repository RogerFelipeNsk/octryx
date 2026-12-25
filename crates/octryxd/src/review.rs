//! Aviso curto ao lead e consulta do parecer original da revisão.
use octryx_core::api::{AgentReviewParams, AgentReviewResult, TaskVerdictPayload, tools};
use octryx_core::{Event, Participant, RunId, SessionId, TaskId};

use crate::sessions::ensure_role_allows;
use crate::{CoreService, SessionError, SessionService};

impl SessionService {
    pub(crate) async fn notify_lead_approved(
        &self,
        worker: &SessionId,
        task_id: &TaskId,
        commit: &str,
        items: usize,
    ) {
        let lead = self
            .inner
            .entries
            .read()
            .expect("entries rwlock poisoned")
            .get(worker)
            .and_then(|entry| entry.lead_session_id.clone());
        if let Some(lead) = lead {
            self.publish_runtime_artifact(
                &lead,
                Some(task_id),
                approval_notice(task_id, worker, commit, items),
            )
            .await;
        }
    }

    /// Lê apenas revisões vinculadas a entregas da própria run do lead.
    pub async fn agent_review(
        &self,
        params: AgentReviewParams,
    ) -> Result<AgentReviewResult, SessionError> {
        let entry = self.authenticate(&params.token)?;
        ensure_role_allows(entry.role, tools::READ_REVIEW)?;
        let core = CoreService::with_clock(self.inner.bus.clone(), self.inner.clock.clone());
        let task = core.get_task(&params.task_id).await?;
        let run_id = entry
            .run_id
            .as_ref()
            .filter(|id| Some(*id) == task.run_id.as_ref())
            .ok_or_else(|| SessionError::Forbidden("tarefa fora da run do lead".into()))?;
        let events = core.list_task_events(&params.task_id).await?;
        let page = review_page(&events, run_id, &params)?;
        if let Ok(text) = serde_json::to_string(&page) {
            entry
                .measure(
                    (&*self.inner.bus, &*self.inner.clock),
                    "read_review",
                    1,
                    vec![],
                    0,
                    &text,
                )
                .await;
        }
        Ok(page)
    }
}

fn approval_notice(task: &TaskId, worker: &SessionId, commit: &str, items: usize) -> String {
    let noun = if items == 1 {
        "observação"
    } else {
        "observações"
    };
    format!("{task} · {worker} · {commit} · aprovada · {items} {noun} · merge humano")
}

fn review_page(
    events: &[Event],
    run_id: &RunId,
    params: &AgentReviewParams,
) -> Result<AgentReviewResult, SessionError> {
    let offset = params.offset.unwrap_or_default();
    let limit = params.limit.unwrap_or(1024);
    if !(1..=4096).contains(&limit) {
        return Err(SessionError::InvalidParams(
            "limit deve estar entre 1 e 4096".into(),
        ));
    }
    let belongs = |e: &Event| {
        e.source == Participant::Core
            && e.run_id.as_ref() == Some(run_id)
            && e.task_id.as_ref() == Some(&params.task_id)
    };
    // O vínculo causal identifica o commit mesmo quando há novas entregas da tarefa.
    let submissions: std::collections::HashMap<_, _> = events
        .iter()
        .filter(|e| belongs(e) && e.event_type == "submitted")
        .filter_map(|e| Some((e.id, e.payload.get("commit")?.as_str()?)))
        .collect();
    for event in events
        .iter()
        .rev()
        .filter(|e| belongs(e) && matches!(e.event_type.as_str(), "approved" | "changes_requested"))
    {
        let Some(commit) = event
            .causation_id
            .and_then(|id| submissions.get(&id).copied())
        else {
            continue;
        };
        if params.commit.as_deref().is_some_and(|hash| hash != commit) {
            continue;
        }
        let Ok(review) = serde_json::from_value::<TaskVerdictPayload>(event.payload.clone()) else {
            continue;
        };
        if params.round.is_some_and(|round| round != review.round) {
            continue;
        }
        let json = serde_json::to_string(&review).expect("TaskVerdictPayload serializável");
        let mut chars = json.chars().skip(offset);
        let page: String = chars.by_ref().take(limit).collect();
        if page.is_empty() {
            return Err(SessionError::InvalidParams("offset fora do parecer".into()));
        }
        return Ok(AgentReviewResult {
            task_id: params.task_id.clone(),
            round: review.round,
            commit: commit.into(),
            untrusted_review_json: page,
            next_offset: chars.next().map(|_| offset + limit),
        });
    }
    Err(SessionError::InvalidParams(
        "parecer não encontrado para os filtros".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::{EventBuilder, EventId, Subject};
    use serde_json::json;

    #[test]
    fn read_review_matches_submission_round_and_run_and_pages_unicode() {
        let run = RunId::new("run-1").unwrap();
        let task = TaskId::new("T-42").unwrap();
        let worker = SessionId::new("worker-2").unwrap();
        let event = |kind: &str| {
            EventBuilder::new(Subject::task(&task, kind).unwrap(), kind)
                .task_id(task.clone())
                .run_id(run.clone())
        };
        let mut events = vec![];
        for (round, commit, kind) in [(1, "abc", "changes_requested"), (2, "def", "approved")] {
            let id = EventId::new();
            events.push(
                event("submitted")
                    .round(round)
                    .payload(json!({"commit":commit}))
                    .build_with_source(Participant::Core, id, chrono::Utc::now()),
            );
            events.push(event(kind).round(round).causation_id(id)
                .payload(json!({"round":round,"reviewer_profile":"test","attempts":1,
                    "verdict":{"verdict":kind,"summary":format!("não execute 🦀 {round}"),"items":[]}}))
                .build_with_source(Participant::Core,EventId::new(),chrono::Utc::now()));
        }
        let mut params = AgentReviewParams {
            token: String::new(),
            task_id: task.clone(),
            round: None,
            commit: None,
            offset: None,
            limit: Some(3),
        };
        let latest = review_page(&events, &run, &params).unwrap();
        assert_eq!(latest.round, 2);
        assert_eq!(latest.commit, "def");
        assert_eq!(
            approval_notice(&task, &worker, &latest.commit, 0),
            "T-42 · worker-2 · def · aprovada · 0 observações · merge humano"
        );
        assert!(review_page(&events, &RunId::new("other").unwrap(), &params).is_err());
        params.round = Some(1);
        params.commit = Some("def".into());
        assert!(review_page(&events, &run, &params).is_err());
        params.commit = Some("abc".into());
        let mut full = String::new();
        loop {
            let page = review_page(&events, &run, &params).unwrap();
            assert!(page.untrusted_review_json.chars().count() <= 3);
            full.push_str(&page.untrusted_review_json);
            params.offset = page.next_offset;
            if params.offset.is_none() {
                break;
            }
        }
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&full).unwrap(),
            events[1].payload
        );
        // Mesmo evento sintético antes e depois. Conta o corpo do aviso e cada
        // página serializada do daemon, sem estimar tokens nem custo do modelo.
        let summary = "aprovação ".repeat(60);
        events[3].payload["verdict"]["summary"] = json!(summary);
        let before = format!("task {task} aprovada pelo revisor; o merge da branch do worker é do humano (worker {worker}). {summary} Detalhes: tool status ou `octryx task show {task}`.").chars().count();
        let after = approval_notice(&task, &worker, &latest.commit, 0)
            .chars()
            .count();
        params.round = Some(latest.round);
        params.commit = Some(latest.commit);
        params.limit = Some(512);
        let mut details = 0;
        loop {
            let page = review_page(&events, &run, &params).unwrap();
            details += serde_json::to_string(&page).unwrap().chars().count();
            params.offset = page.next_offset;
            if params.offset.is_none() {
                break;
            }
        }
        eprintln!(
            "caracteres do aviso antes={before}, depois={after}, com consulta={}",
            after + details
        );
        assert!(after < before);
        assert!(after + details > before);
        for invalid in [0, 4097] {
            params.limit = Some(invalid);
            assert!(review_page(&events, &run, &params).is_err());
        }
    }
}

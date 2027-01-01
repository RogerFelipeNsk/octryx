use chrono::{Duration, TimeZone, Utc};
use octryx_core::{
    ApplyError, Event, EventBuilder, EventId, Limits, Participant, RunId, Subject, Task, TaskId,
    TaskState, TaskStatus, TransitionError, transition,
};

fn sample_task() -> Task {
    Task {
        id: TaskId::new("TASK-1").unwrap(),
        run_id: Some(RunId::new("R1").unwrap()),
        parent: None,
        assignee: None,
        repo: ".".to_string(),
        base_ref: "main".to_string(),
        base_ref_explicit: false,
        delivery: None,
        goal: "Implementar módulo".to_string(),
        context: None,
        acceptance: vec!["passa nos testes".to_string()],
        allowed_paths: vec!["src/**".to_string()],
        checks: vec![],
        limits: Limits::default(),
    }
}

fn ts_offset(secs: i64) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap() + Duration::seconds(secs)
}

fn all_statuses() -> [TaskStatus; 11] {
    [
        TaskStatus::Created,
        TaskStatus::Assigned,
        TaskStatus::InProgress,
        TaskStatus::Submitted,
        TaskStatus::Checking,
        TaskStatus::Reviewing,
        TaskStatus::ChangesRequested,
        TaskStatus::Approved,
        TaskStatus::Blocked,
        TaskStatus::Escalated,
        TaskStatus::Cancelled,
    ]
}

fn state_in(status: TaskStatus, round: u32, rounds_total: u32) -> TaskState {
    TaskState {
        task_id: TaskId::new("TASK-1").unwrap(),
        run_id: Some(RunId::new("R1").unwrap()),
        status,
        round,
        rounds_total,
        assignee: Some(Participant::agent("codex-1").unwrap()),
        revision: 1,
        created_at: ts_offset(0),
        updated_at: ts_offset(0),
        last_diff_hash: None,
        last_failure_sig: None,
        contract: Some(sample_task()),
        base_commit: None,
    }
}

#[test]
fn every_valid_transition_in_table_updates_state_round_and_revision() {
    let core = Participant::Core;
    let human = Participant::Human;

    // — -> CREATED
    let created = TaskState::create(sample_task(), &core, ts_offset(1)).unwrap();
    assert_eq!(created.status, TaskStatus::Created);
    assert_eq!(created.round, 0);
    assert_eq!(created.rounds_total, 0);
    assert_eq!(created.revision, 1);

    // CREATED -> ASSIGNED
    let assigned = transition(&created, TaskStatus::Assigned, &core, ts_offset(2)).unwrap();
    assert_eq!(assigned.status, TaskStatus::Assigned);
    assert_eq!(assigned.round, 0);
    assert_eq!(assigned.revision, 2);

    // ASSIGNED -> IN_PROGRESS (round = 1)
    let in_prog = transition(&assigned, TaskStatus::InProgress, &core, ts_offset(3)).unwrap();
    assert_eq!(in_prog.status, TaskStatus::InProgress);
    assert_eq!(in_prog.round, 1);
    assert_eq!(in_prog.rounds_total, 1);

    // IN_PROGRESS -> SUBMITTED
    let submitted = transition(&in_prog, TaskStatus::Submitted, &core, ts_offset(4)).unwrap();
    assert_eq!(submitted.status, TaskStatus::Submitted);
    assert_eq!(submitted.round, 1);

    // Só o Core devolve a entrega e conserva ambos os contadores.
    let returned = transition(&submitted, TaskStatus::InProgress, &core, ts_offset(5)).unwrap();
    assert_eq!(returned.round, submitted.round);
    assert_eq!(returned.rounds_total, submitted.rounds_total);
    assert_eq!(returned.revision, submitted.revision + 1);
    assert!(matches!(
        transition(&submitted, TaskStatus::InProgress, &human, ts_offset(5)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));

    // SUBMITTED -> CHECKING
    let checking = transition(&submitted, TaskStatus::Checking, &core, ts_offset(5)).unwrap();
    assert_eq!(checking.status, TaskStatus::Checking);

    // CHECKING -> CHANGES_REQUESTED (checks.failed)
    let cr_checks =
        transition(&checking, TaskStatus::ChangesRequested, &core, ts_offset(6)).unwrap();
    assert_eq!(cr_checks.status, TaskStatus::ChangesRequested);
    assert_eq!(cr_checks.round, 1);

    // CHANGES_REQUESTED -> IN_PROGRESS (round += 1)
    let in_prog_2 = transition(&cr_checks, TaskStatus::InProgress, &core, ts_offset(7)).unwrap();
    assert_eq!(in_prog_2.status, TaskStatus::InProgress);
    assert_eq!(in_prog_2.round, 2);
    assert_eq!(in_prog_2.rounds_total, 2);

    // CHECKING -> REVIEWING -> CHANGES_REQUESTED -> IN_PROGRESS -> REVIEWING -> APPROVED
    let reviewing = transition(&checking, TaskStatus::Reviewing, &core, ts_offset(8)).unwrap();
    assert_eq!(reviewing.status, TaskStatus::Reviewing);

    let cr_review = transition(
        &reviewing,
        TaskStatus::ChangesRequested,
        &core,
        ts_offset(9),
    )
    .unwrap();
    assert_eq!(cr_review.status, TaskStatus::ChangesRequested);

    let approved = transition(&reviewing, TaskStatus::Approved, &core, ts_offset(10)).unwrap();
    assert_eq!(approved.status, TaskStatus::Approved);

    // IN_PROGRESS -> BLOCKED -> IN_PROGRESS (Human, round = 1, rounds_total acumula)
    let blocked = transition(&in_prog_2, TaskStatus::Blocked, &core, ts_offset(11)).unwrap();
    assert_eq!(blocked.status, TaskStatus::Blocked);
    let unblocked = transition(&blocked, TaskStatus::InProgress, &human, ts_offset(12)).unwrap();
    assert_eq!(unblocked.status, TaskStatus::InProgress);
    assert_eq!(unblocked.round, 1);
    assert_eq!(unblocked.rounds_total, 3);

    // ESCALATED de IN_PROGRESS, CHANGES_REQUESTED e REVIEWING; retorno por Human zera round para 1
    let esc_1 = transition(&in_prog_2, TaskStatus::Escalated, &core, ts_offset(13)).unwrap();
    assert_eq!(esc_1.status, TaskStatus::Escalated);
    let esc_2 = transition(&cr_review, TaskStatus::Escalated, &core, ts_offset(14)).unwrap();
    assert_eq!(esc_2.status, TaskStatus::Escalated);
    let esc_3 = transition(&reviewing, TaskStatus::Escalated, &core, ts_offset(15)).unwrap();
    assert_eq!(esc_3.status, TaskStatus::Escalated);

    let resumed_esc = transition(&esc_1, TaskStatus::InProgress, &human, ts_offset(16)).unwrap();
    assert_eq!(resumed_esc.round, 1);
    assert_eq!(resumed_esc.rounds_total, 3);

    // CREATED -> CANCELLED (Core e Human) e IN_PROGRESS -> CANCELLED (Core e Human)
    assert_eq!(
        transition(&created, TaskStatus::Cancelled, &core, ts_offset(17))
            .unwrap()
            .status,
        TaskStatus::Cancelled
    );
    assert_eq!(
        transition(&created, TaskStatus::Cancelled, &human, ts_offset(18))
            .unwrap()
            .status,
        TaskStatus::Cancelled
    );
    assert_eq!(
        transition(&in_prog, TaskStatus::Cancelled, &core, ts_offset(19))
            .unwrap()
            .status,
        TaskStatus::Cancelled
    );
    assert_eq!(
        transition(&in_prog, TaskStatus::Cancelled, &human, ts_offset(20))
            .unwrap()
            .status,
        TaskStatus::Cancelled
    );

    // D21: ASSIGNED, CHANGES_REQUESTED, BLOCKED e ESCALATED -> CANCELLED (Core e Human)
    for (idx, st) in [assigned, cr_checks, blocked, esc_1].iter().enumerate() {
        let offset = 21 + i64::try_from(idx * 2).unwrap();
        let by_core = transition(st, TaskStatus::Cancelled, &core, ts_offset(offset)).unwrap();
        assert_eq!(by_core.status, TaskStatus::Cancelled);
        assert_eq!(by_core.round, st.round);
        assert_eq!(by_core.revision, st.revision + 1);

        let by_human =
            transition(st, TaskStatus::Cancelled, &human, ts_offset(offset + 1)).unwrap();
        assert_eq!(by_human.status, TaskStatus::Cancelled);
        assert_eq!(by_human.round, st.round);
        assert_eq!(by_human.revision, st.revision + 1);
    }
}

#[test]
fn human_resumes_review_without_changing_round() {
    let state = state_in(TaskStatus::Escalated, 2, 4);
    let next = transition(
        &state,
        TaskStatus::Reviewing,
        &Participant::Human,
        ts_offset(5),
    )
    .unwrap();
    assert_eq!((next.round, next.rounds_total), (2, 4));
    assert!(matches!(
        transition(
            &state,
            TaskStatus::Reviewing,
            &Participant::Core,
            ts_offset(5)
        ),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    let event = EventBuilder::new(
        Subject::task(&state.task_id, "review_resumed").unwrap(),
        "review_resumed",
    )
    .task_id(state.task_id.clone())
    .build_with_source(Participant::Human, EventId::new(), ts_offset(5));
    assert_eq!(TaskState::apply(Some(&state), &event).unwrap(), next);
}

#[test]
fn reviewing_can_be_cancelled_by_core_or_human() {
    let state = state_in(TaskStatus::Reviewing, 2, 4);
    for actor in [Participant::Core, Participant::Human] {
        let event = EventBuilder::new(
            Subject::task(&state.task_id, "cancelled").unwrap(),
            "cancelled",
        )
        .task_id(state.task_id.clone())
        .build_with_source(actor.clone(), EventId::new(), ts_offset(5));
        let result = transition(&state, TaskStatus::Cancelled, &actor, ts_offset(5)).unwrap();
        assert_eq!(result.status, TaskStatus::Cancelled);
        assert_eq!(result.round, 2);
        assert_eq!(result.rounds_total, 4);
        assert_eq!(result.revision, state.revision + 1);
        assert_eq!(TaskState::apply(Some(&state), &event).unwrap(), result);
    }
    assert!(matches!(
        transition(
            &state,
            TaskStatus::Cancelled,
            &Participant::agent("worker-1").unwrap(),
            ts_offset(5)
        ),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
}

#[test]
fn in_progress_reassignment_requires_a_different_responsible_and_keeps_the_epoch() {
    let current = state_in(TaskStatus::InProgress, 2, 4);
    let from = Participant::agent("codex-1").unwrap();
    let to = Participant::agent("codex-2").unwrap();
    let core = Participant::Core;
    let reassigned = current
        .reassign(&from, to.clone(), &core, ts_offset(10))
        .unwrap();

    assert_eq!(reassigned.status, TaskStatus::InProgress);
    assert_eq!(reassigned.assignee, Some(to.clone()));
    assert_eq!(reassigned.round, current.round);
    assert_eq!(reassigned.rounds_total, current.rounds_total);
    assert_eq!(reassigned.revision, current.revision + 1);

    let unchanged = current
        .reassign(&from, from.clone(), &core, ts_offset(11))
        .unwrap_err();
    assert!(matches!(
        unchanged,
        TransitionError::InvalidReassignment { .. }
    ));
    let wrong_from = current
        .reassign(
            &Participant::agent("codex-other").unwrap(),
            to.clone(),
            &core,
            ts_offset(12),
        )
        .unwrap_err();
    assert!(matches!(
        wrong_from,
        TransitionError::InvalidReassignment { .. }
    ));
    assert!(matches!(
        current.reassign(&from, to.clone(), &Participant::Human, ts_offset(13)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    let blocked = state_in(TaskStatus::Blocked, 2, 4);
    assert!(matches!(
        blocked.reassign(&from, to, &core, ts_offset(14)),
        Err(TransitionError::InvalidTransition { .. })
    ));
}

#[test]
fn exhaustive_invalid_transitions_are_rejected() {
    let valid_pairs = [
        (TaskStatus::Created, TaskStatus::Assigned),
        (TaskStatus::Created, TaskStatus::Cancelled),
        (TaskStatus::Assigned, TaskStatus::InProgress),
        (TaskStatus::Assigned, TaskStatus::Cancelled),
        (TaskStatus::InProgress, TaskStatus::Submitted),
        (TaskStatus::InProgress, TaskStatus::Blocked),
        (TaskStatus::InProgress, TaskStatus::Escalated),
        (TaskStatus::InProgress, TaskStatus::InProgress),
        (TaskStatus::InProgress, TaskStatus::Cancelled),
        (TaskStatus::Submitted, TaskStatus::InProgress),
        (TaskStatus::Submitted, TaskStatus::Checking),
        (TaskStatus::Checking, TaskStatus::ChangesRequested),
        (TaskStatus::Checking, TaskStatus::Reviewing),
        (TaskStatus::Checking, TaskStatus::Escalated),
        (TaskStatus::Reviewing, TaskStatus::Approved),
        (TaskStatus::Reviewing, TaskStatus::ChangesRequested),
        (TaskStatus::Reviewing, TaskStatus::Escalated),
        (TaskStatus::Reviewing, TaskStatus::Cancelled),
        (TaskStatus::ChangesRequested, TaskStatus::InProgress),
        (TaskStatus::ChangesRequested, TaskStatus::Escalated),
        (TaskStatus::ChangesRequested, TaskStatus::Cancelled),
        (TaskStatus::Escalated, TaskStatus::InProgress),
        (TaskStatus::Escalated, TaskStatus::Checking),
        (TaskStatus::Escalated, TaskStatus::Reviewing),
        (TaskStatus::Escalated, TaskStatus::Cancelled),
        (TaskStatus::Blocked, TaskStatus::InProgress),
        (TaskStatus::Blocked, TaskStatus::Cancelled),
    ];

    let core = Participant::Core;
    for from in all_statuses() {
        for to in all_statuses() {
            if valid_pairs.contains(&(from, to)) {
                continue;
            }
            let st = state_in(from, 1, 1);
            let err = transition(&st, to, &core, ts_offset(5)).unwrap_err();
            if from.is_terminal() {
                assert_eq!(
                    err,
                    TransitionError::TerminalState {
                        status: from,
                        attempted: to
                    }
                );
            } else {
                assert_eq!(err, TransitionError::InvalidTransition { from, to });
            }
        }
    }
}

#[test]
fn actor_permissions_are_enforced() {
    let core = Participant::Core;
    let human = Participant::Human;
    let agent = Participant::agent("codex-1").unwrap();

    // Criação só Core
    assert!(matches!(
        TaskState::create(sample_task(), &human, ts_offset(0)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    assert!(matches!(
        TaskState::create(sample_task(), &agent, ts_offset(0)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));

    // ESCALATED -> IN_PROGRESS e BLOCKED -> IN_PROGRESS só Human
    let escalated = state_in(TaskStatus::Escalated, 2, 2);
    assert!(matches!(
        transition(&escalated, TaskStatus::InProgress, &core, ts_offset(1)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    assert!(matches!(
        transition(&escalated, TaskStatus::InProgress, &agent, ts_offset(1)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    assert!(transition(&escalated, TaskStatus::InProgress, &human, ts_offset(1)).is_ok());

    let blocked = state_in(TaskStatus::Blocked, 1, 1);
    assert!(matches!(
        transition(&blocked, TaskStatus::InProgress, &core, ts_offset(1)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    assert!(matches!(
        transition(&blocked, TaskStatus::InProgress, &agent, ts_offset(1)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
    assert!(transition(&blocked, TaskStatus::InProgress, &human, ts_offset(1)).is_ok());

    // Agentes nunca podem transicionar
    let created = state_in(TaskStatus::Created, 0, 0);
    assert!(matches!(
        transition(&created, TaskStatus::Assigned, &agent, ts_offset(1)),
        Err(TransitionError::UnauthorizedActor { .. })
    ));
}

#[test]
fn terminal_states_reject_any_transition_and_event() {
    let core = Participant::Core;
    let human = Participant::Human;

    for terminal in [TaskStatus::Approved, TaskStatus::Cancelled] {
        let st = state_in(terminal, 1, 1);
        for target in all_statuses() {
            for actor in [&core, &human] {
                let err = transition(&st, target, actor, ts_offset(1)).unwrap_err();
                assert_eq!(
                    err,
                    TransitionError::TerminalState {
                        status: terminal,
                        attempted: target
                    }
                );
            }
        }

        let ev = EventBuilder::new(
            Subject::task(&st.task_id, "cancelled").unwrap(),
            "cancelled",
        )
        .task_id(st.task_id.clone())
        .build_with_source(human.clone(), EventId::new(), ts_offset(2));

        assert!(matches!(
            TaskState::apply(Some(&st), &ev),
            Err(ApplyError::Transition(
                TransitionError::TerminalState { .. }
            ))
        ));
    }
}

#[test]
fn projection_apply_matches_step_by_step_transitions() {
    let task = sample_task();
    let task_id = task.id.clone();
    let core = Participant::Core;
    let human = Participant::Human;
    let agent = Participant::agent("codex-1").unwrap();

    let events: Vec<Event> = vec![
        EventBuilder::new(Subject::task(&task_id, "created").unwrap(), "created")
            .task_id(task_id.clone())
            .payload(serde_json::to_value(&task).unwrap())
            .build_with_source(core.clone(), EventId::new(), ts_offset(1)),
        EventBuilder::new(Subject::task(&task_id, "assigned").unwrap(), "assigned")
            .task_id(task_id.clone())
            .payload(serde_json::json!({ "assignee": agent }))
            .build_with_source(core.clone(), EventId::new(), ts_offset(2)),
        EventBuilder::new(Subject::task(&task_id, "started").unwrap(), "started")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(3)),
        EventBuilder::new(Subject::task(&task_id, "submitted").unwrap(), "submitted")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(4)),
        EventBuilder::new(Subject::task(&task_id, "checking").unwrap(), "checking")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(5)),
        EventBuilder::new(
            Subject::task(&task_id, "checks.failed").unwrap(),
            "checks.failed",
        )
        .task_id(task_id.clone())
        .build_with_source(core.clone(), EventId::new(), ts_offset(6)),
        EventBuilder::new(Subject::task(&task_id, "resumed").unwrap(), "resumed")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(7)),
        EventBuilder::new(Subject::task(&task_id, "escalated").unwrap(), "escalated")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(8)),
        EventBuilder::new(Subject::task(&task_id, "resumed").unwrap(), "resumed")
            .task_id(task_id.clone())
            .build_with_source(human.clone(), EventId::new(), ts_offset(9)),
        EventBuilder::new(Subject::task(&task_id, "submitted").unwrap(), "submitted")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(10)),
        EventBuilder::new(Subject::task(&task_id, "checking").unwrap(), "checking")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(11)),
        EventBuilder::new(
            Subject::task(&task_id, "checks.passed").unwrap(),
            "checks.passed",
        )
        .task_id(task_id.clone())
        .build_with_source(core.clone(), EventId::new(), ts_offset(12)),
        EventBuilder::new(Subject::task(&task_id, "approved").unwrap(), "approved")
            .task_id(task_id.clone())
            .build_with_source(core.clone(), EventId::new(), ts_offset(13)),
    ];

    // Passo a passo via transition()
    let s1 = TaskState::create(task, &core, ts_offset(1)).unwrap();
    let s2 = s1.assign(agent, &core, ts_offset(2)).unwrap();
    let s3 = transition(&s2, TaskStatus::InProgress, &core, ts_offset(3)).unwrap();
    let s4 = transition(&s3, TaskStatus::Submitted, &core, ts_offset(4)).unwrap();
    let s5 = transition(&s4, TaskStatus::Checking, &core, ts_offset(5)).unwrap();
    let s6 = transition(&s5, TaskStatus::ChangesRequested, &core, ts_offset(6)).unwrap();
    let s7 = transition(&s6, TaskStatus::InProgress, &core, ts_offset(7)).unwrap();
    let s8 = transition(&s7, TaskStatus::Escalated, &core, ts_offset(8)).unwrap();
    let s9 = transition(&s8, TaskStatus::InProgress, &human, ts_offset(9)).unwrap();
    let s10 = transition(&s9, TaskStatus::Submitted, &core, ts_offset(10)).unwrap();
    let s11 = transition(&s10, TaskStatus::Checking, &core, ts_offset(11)).unwrap();
    let s12 = transition(&s11, TaskStatus::Reviewing, &core, ts_offset(12)).unwrap();
    let direct_final = transition(&s12, TaskStatus::Approved, &core, ts_offset(13)).unwrap();

    // Projeção por apply() (duas passadas devem produzir o mesmo estado)
    let mut projected_a: Option<TaskState> = None;
    let mut projected_b: Option<TaskState> = None;
    for ev in &events {
        projected_a = Some(TaskState::apply(projected_a.as_ref(), ev).unwrap());
        projected_b = Some(TaskState::apply(projected_b.as_ref(), ev).unwrap());
    }

    let projected = projected_a.unwrap();
    assert_eq!(projected, projected_b.unwrap());
    assert_eq!(projected, direct_final);
    assert_eq!(projected.status, TaskStatus::Approved);
    assert_eq!(projected.round, 1);
    assert_eq!(projected.rounds_total, 3);
    assert_eq!(projected.revision, 13);
}

#[test]
fn apply_rejects_mismatched_event_type_for_state() {
    // Em REVIEWING, checks.failed não é aceito (só changes_requested).
    let reviewing = state_in(TaskStatus::Reviewing, 1, 1);
    let ev = EventBuilder::new(
        Subject::task(&reviewing.task_id, "checks.failed").unwrap(),
        "checks.failed",
    )
    .task_id(reviewing.task_id.clone())
    .build_with_source(Participant::Core, EventId::new(), ts_offset(5));

    assert!(matches!(
        TaskState::apply(Some(&reviewing), &ev),
        Err(ApplyError::IncompatibleEvent { .. })
    ));
}

#[test]
fn assignment_records_the_commit_the_worktree_started_from() {
    let task = sample_task();
    let id = task.id.clone();
    let event = |kind: &str, payload: serde_json::Value, at: i64| {
        EventBuilder::new(Subject::task(&id, kind).unwrap(), kind)
            .task_id(id.clone())
            .payload(payload)
            .build_with_source(Participant::Core, EventId::new(), ts_offset(at))
    };
    let (first, second) = (
        Participant::agent("w-1").unwrap(),
        Participant::agent("w-2").unwrap(),
    );
    let requested = task.base_ref.clone();
    let created = TaskState::create(task, &Participant::Core, ts_offset(1)).unwrap();

    // Evento gravado antes do campo: vale a referência do contrato.
    let old = event("assigned", serde_json::json!({ "assignee": first }), 2);
    let old = TaskState::apply(Some(&created), &old).unwrap();
    assert_eq!(old.base_commit, None);
    assert_eq!(old.contract_on_base().unwrap().base_ref, requested);
    assert!(
        serde_json::to_value(&old)
            .unwrap()
            .get("base_commit")
            .is_none()
    );

    let assigned = event(
        "assigned",
        serde_json::json!({ "assignee": first, "base_commit": "abc123" }),
        2,
    );
    let assigned = TaskState::apply(Some(&created), &assigned).unwrap();
    assert_eq!(assigned.contract_on_base().unwrap().base_ref, "abc123");
    assert_eq!(assigned.contract.as_ref().unwrap().base_ref, requested);

    // Reatribuição no mesmo worktree mantém a base; com worktree novo, troca.
    let started = event("started", serde_json::json!({}), 3);
    let started = TaskState::apply(Some(&assigned), &started).unwrap();
    let same = event(
        "reassigned",
        serde_json::json!({ "from": first, "to": second }),
        4,
    );
    let same = TaskState::apply(Some(&started), &same).unwrap();
    assert_eq!(same.base_commit.as_deref(), Some("abc123"));
    let fresh = event(
        "reassigned",
        serde_json::json!({ "from": first, "to": second, "base_commit": "def456" }),
        4,
    );
    let fresh = TaskState::apply(Some(&started), &fresh).unwrap();
    assert_eq!(fresh.base_commit.as_deref(), Some("def456"));

    let invalid = event(
        "assigned",
        serde_json::json!({ "assignee": first, "base_commit": 7 }),
        2,
    );
    assert!(matches!(
        TaskState::apply(Some(&created), &invalid),
        Err(ApplyError::InvalidPayload { .. })
    ));
}

#[test]
fn base_updated_updates_base_commit_without_changing_status_or_round() {
    let task = sample_task();
    let task_id = task.id.clone();
    let event = |event_type: &str, payload: serde_json::Value, source: Participant, at: i64| {
        let subject = Subject::task(&task_id, event_type).unwrap();
        EventBuilder::new(subject, event_type)
            .task_id(task_id.clone())
            .payload(payload)
            .build_with_source(source, EventId::new(), ts_offset(at))
    };
    let core = Participant::Core;
    let lead = Participant::agent("lead-1").unwrap();
    let worker = Participant::agent("w-1").unwrap();

    let ev_created = event(
        "created",
        serde_json::to_value(&task).unwrap(),
        core.clone(),
        1,
    );
    let ev_assigned = event(
        "assigned",
        serde_json::json!({ "assignee": worker, "base_commit": "aaa111" }),
        core.clone(),
        2,
    );
    let ev_upd_assigned = event(
        "base_updated",
        serde_json::json!({
            "previous_base_commit": "aaa111",
            "base_commit": "bbb222",
            "base_ref": "main",
            "requested_by": lead,
        }),
        core.clone(),
        3,
    );
    let ev_started = event("started", serde_json::json!({}), core.clone(), 4);
    let ev_upd_in_prog = event(
        "base_updated",
        serde_json::json!({
            "previous_base_commit": "bbb222",
            "base_commit": "ccc333",
            "base_ref": "main",
            "requested_by": lead,
        }),
        core.clone(),
        5,
    );
    let ev_submitted = event("submitted", serde_json::json!({}), core.clone(), 6);
    let ev_checking = event("checking", serde_json::json!({}), core.clone(), 7);
    let ev_failed = event("checks.failed", serde_json::json!({}), core.clone(), 8);
    let ev_upd_cr = event(
        "base_updated",
        serde_json::json!({
            "previous_base_commit": "ccc333",
            "base_commit": "ddd444",
            "base_ref": "trunk",
            "requested_by": lead,
        }),
        core.clone(),
        9,
    );

    let created = TaskState::apply(None, &ev_created).unwrap();
    let assigned = TaskState::apply(Some(&created), &ev_assigned).unwrap();
    let upd_assigned = TaskState::apply(Some(&assigned), &ev_upd_assigned).unwrap();
    assert_eq!(upd_assigned.status, TaskStatus::Assigned);
    assert_eq!(upd_assigned.round, assigned.round);
    assert_eq!(upd_assigned.rounds_total, assigned.rounds_total);
    assert_eq!(upd_assigned.revision, assigned.revision + 1);
    assert_eq!(upd_assigned.base_commit.as_deref(), Some("bbb222"));

    let started = TaskState::apply(Some(&upd_assigned), &ev_started).unwrap();
    let upd_in_prog = TaskState::apply(Some(&started), &ev_upd_in_prog).unwrap();
    assert_eq!(upd_in_prog.status, TaskStatus::InProgress);
    assert_eq!(upd_in_prog.round, 1);
    assert_eq!(upd_in_prog.rounds_total, 1);
    assert_eq!(upd_in_prog.base_commit.as_deref(), Some("ccc333"));

    let submitted = TaskState::apply(Some(&upd_in_prog), &ev_submitted).unwrap();
    let checking = TaskState::apply(Some(&submitted), &ev_checking).unwrap();
    let cr = TaskState::apply(Some(&checking), &ev_failed).unwrap();
    let upd_cr = TaskState::apply(Some(&cr), &ev_upd_cr).unwrap();
    assert_eq!(upd_cr.status, TaskStatus::ChangesRequested);
    assert_eq!(upd_cr.round, cr.round);
    assert_eq!(upd_cr.rounds_total, cr.rounds_total);
    assert_eq!(upd_cr.base_commit.as_deref(), Some("ddd444"));
    assert_eq!(upd_cr.contract_on_base().unwrap().base_ref, "ddd444");

    // Rebuild do log dá exatamente o mesmo estado.
    let log = [
        ev_created,
        ev_assigned,
        ev_upd_assigned,
        ev_started,
        ev_upd_in_prog,
        ev_submitted,
        ev_checking,
        ev_failed,
        ev_upd_cr,
    ];
    let mut rebuilt: Option<TaskState> = None;
    for ev in &log {
        rebuilt = Some(TaskState::apply(rebuilt.as_ref(), ev).unwrap());
    }
    assert_eq!(rebuilt.unwrap(), upd_cr);

    // Recusa em status inválido e ator não-Core e payload inválido.
    for bad_state in [&created, &submitted, &checking] {
        let ev = event(
            "base_updated",
            serde_json::json!({ "base_commit": "eee555", "requested_by": lead }),
            core.clone(),
            10,
        );
        assert!(matches!(
            TaskState::apply(Some(bad_state), &ev),
            Err(ApplyError::Transition(
                TransitionError::InvalidTransition { .. }
            ))
        ));
    }
    let bad_actor = event(
        "base_updated",
        serde_json::json!({ "base_commit": "eee555", "requested_by": lead }),
        lead.clone(),
        10,
    );
    assert!(matches!(
        TaskState::apply(Some(&started), &bad_actor),
        Err(ApplyError::Transition(
            TransitionError::UnauthorizedActor { .. }
        ))
    ));
    let bad_payload = event(
        "base_updated",
        serde_json::json!({ "base_commit": "  ", "requested_by": lead }),
        core,
        10,
    );
    assert!(matches!(
        TaskState::apply(Some(&started), &bad_payload),
        Err(ApplyError::InvalidPayload { .. })
    ));
}

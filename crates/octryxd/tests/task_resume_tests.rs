use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use octryx_bus::{EventBus, SqliteBus, SystemClock};
use octryx_core::api::{
    SessionSpawnParams, TaskChecksPayload, TaskGuardrailPayload, TaskVerdictPayload,
};
use octryx_core::{
    EventBuilder, EventId, Limits, Participant, RunId, SessionId, SessionRole, Subject,
    SubjectFilter, Task, TaskId, TaskStatus, Verdict, VerdictKind,
};
use octryxd::guardrails::TaskEpochHistory;
use octryxd::{CoreService, DaemonConfig, start_daemon};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

fn task(id: &str) -> Task {
    Task {
        id: TaskId::new(id).unwrap(),
        run_id: Some(RunId::new("run-resume").unwrap()),
        parent: None,
        assignee: None,
        repo: "/Users/example/project".to_string(),
        base_ref: "main".to_string(),
        base_ref_explicit: false,
        delivery: None,
        goal: "Resume after a guardrail".to_string(),
        context: None,
        acceptance: vec!["continue".to_string()],
        allowed_paths: vec!["src/**".to_string()],
        checks: Vec::new(),
        limits: Limits::default(),
    }
}

fn make_echo_profile(workdir: &Path) {
    let script = workdir.join("echo.sh");
    fs::write(
        &script,
        "#!/bin/sh\nprintf 'ready> '\nwhile IFS= read -r line; do printf 'got:%s\\nready> ' \"$line\"; done\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        workdir.join("octryx.toml"),
        format!(
            "[notify]\ncommand = []\n\n[agents.echo]\ncommand = \"{}\"\nadapter = \"pty-generic\"\nenv_allow = [\"PATH\"]\n",
            script.display()
        ),
    )
    .unwrap();
}

async fn rpc_call(socket: &Path, method: &str, params: Value) -> Value {
    let stream = UnixStream::connect(socket).await.unwrap();
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let request = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": method, "params": params
    });
    writer
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn wait_for_runtime_text(daemon: &octryxd::DaemonHandle, session: &SessionId, text: &str) {
    let pty = daemon.sessions().get_live_pty(session).unwrap();
    let text = text.to_string();
    let expected = text.clone();
    let found = tokio::task::spawn_blocking(move || {
        pty.wait_for_ring(Duration::from_secs(5), |bytes| {
            String::from_utf8_lossy(bytes).contains(&expected)
        })
    })
    .await
    .unwrap();
    assert!(found, "runtime text not observed in PTY: {text}");
}

async fn make_escalated(core: &CoreService, id: &str, run_id: Option<RunId>, worker: &str) {
    let mut contract = task(id);
    contract.run_id = run_id;
    let task_id = contract.id.clone();
    core.create_task(contract).await.unwrap();
    core.assign_task_from(
        task_id.clone(),
        Participant::Agent(worker.to_string()),
        Participant::Human,
        None,
    )
    .await
    .unwrap();
    core.start_task(task_id.clone(), None).await.unwrap();
    core.escalate_task(
        task_id,
        &TaskGuardrailPayload {
            guardrail: "max_rounds".to_string(),
            reason: "round limit reached".to_string(),
            round: 1,
        },
        None,
    )
    .await
    .unwrap();
}

async fn check_resume_from(initial: TaskStatus, id: &str) {
    let temp = TempDir::new().unwrap();
    let bus: Arc<dyn EventBus> = Arc::new(SqliteBus::open(temp.path().join("octryx.db")).unwrap());
    let core = CoreService::with_clock(bus, Arc::new(SystemClock));
    let task_id = TaskId::new(id).unwrap();
    core.create_task(task(id)).await.unwrap();
    core.assign_task_from(
        task_id.clone(),
        Participant::Agent("worker-a".to_string()),
        Participant::Human,
        None,
    )
    .await
    .unwrap();
    core.start_task(task_id.clone(), None).await.unwrap();
    if initial == TaskStatus::Escalated {
        core.submit_task(
            task_id.clone(),
            Participant::Agent("worker-a".to_string()),
            "old-commit".to_string(),
            None,
        )
        .await
        .unwrap();
        core.begin_checking(task_id.clone(), "old-commit", None)
            .await
            .unwrap();
        core.record_checks_failed(
            task_id.clone(),
            &TaskChecksPayload {
                round: 1,
                commit: "old-commit".to_string(),
                results: Vec::new(),
                scope_violations: Vec::new(),
                sensitive_findings: Vec::new(),
                diff_hash: "old-diff".to_string(),
                failure_signature: Some("old-failure".to_string()),
            },
            None,
        )
        .await
        .unwrap();
    }
    let payload = TaskGuardrailPayload {
        guardrail: "max_rounds".to_string(),
        reason: "round limit reached".to_string(),
        round: 1,
    };
    match initial {
        TaskStatus::Escalated => {
            core.escalate_task(task_id.clone(), &payload, None)
                .await
                .unwrap();
        }
        TaskStatus::Blocked => {
            core.block_task_with_guardrail(task_id.clone(), &payload, None)
                .await
                .unwrap();
        }
        other => panic!("unsupported initial status: {other:?}"),
    }

    let before = core.get_task(&task_id).await.unwrap();
    let (revision, _) = core
        .resume_task(
            task_id.clone(),
            Some("operator cleared the blocker".to_string()),
        )
        .await
        .unwrap();
    let after = core.get_task(&task_id).await.unwrap();
    assert_eq!(after.status, TaskStatus::InProgress);
    assert_eq!(after.revision, revision);
    assert_eq!(after.round, 1);
    assert_eq!(after.rounds_total, before.rounds_total + 1);

    let events = core.list_task_events(&task_id).await.unwrap();
    let resumed = events
        .iter()
        .find(|event| event.event_type == "resumed")
        .unwrap();
    assert_eq!(resumed.source, Participant::Human);
    assert_eq!(resumed.payload["reason"], "operator cleared the blocker");
    let history = TaskEpochHistory::from_task_events(&events, before.created_at);
    assert_eq!(history.epoch_started_at, resumed.ts);
    assert_eq!(history.round_started_at, resumed.ts);
    assert!(history.previous_diff_hashes.is_empty());
    assert!(history.trailing_failure_signatures.is_empty());
    assert!(history.previous_verdicts.is_empty());
    let request = core
        .list_events(
            &SubjectFilter::parse("requests.task.resume").unwrap(),
            None,
            10,
        )
        .await
        .unwrap()
        .into_iter()
        .find(|event| event.task_id.as_ref() == Some(&task_id))
        .unwrap();
    assert_eq!(request.source, Participant::Human);
    assert_eq!(resumed.causation_id, Some(request.id));
}

#[test]
fn review_resumed_by_human_starts_a_new_epoch_and_round() {
    let start = chrono::Utc::now();
    let later = start + chrono::Duration::hours(2);
    let id = TaskId::new("T-EPOCH").unwrap();
    let previous = EventBuilder::new(Subject::task(&id, "started").unwrap(), "started")
        .task_id(id.clone())
        .build_with_source(Participant::Core, EventId::new(), start);
    let event = EventBuilder::new(
        Subject::task(&id, "review_resumed").unwrap(),
        "review_resumed",
    )
    .task_id(id)
    .build_with_source(Participant::Human, EventId::new(), later);
    let history = TaskEpochHistory::from_task_events(&[previous, event], start);
    assert_eq!(history.epoch_started_at, later);
    assert_eq!(history.round_started_at, later);
}

#[test]
fn reassigned_preserva_epoca_falhas_e_pausas() {
    let start = chrono::Utc::now();
    let later = start + chrono::Duration::minutes(40);
    let now = later + chrono::Duration::minutes(10);
    let id = TaskId::new("T-REASSIGN-EPOCH").unwrap();
    let event = |kind: &str, ts, payload: Value| {
        EventBuilder::new(Subject::task(&id, kind).unwrap(), kind)
            .task_id(id.clone())
            .payload(payload)
            .build_with_source(Participant::Core, EventId::new(), ts)
    };
    let events = [
        event("started", start, serde_json::json!({})),
        event(
            "checks.failed",
            start + chrono::Duration::minutes(2),
            serde_json::json!({
                "round": 1, "commit": "abc", "results": [], "scope_violations": [],
                "sensitive_findings": [], "diff_hash": "hash", "failure_signature": "erro"
            }),
        ),
        event("reassigned", later, serde_json::json!({})),
    ];
    let history = TaskEpochHistory::from_task_events(&events, start).with_pause_intervals(
        &[
            (
                start + chrono::Duration::minutes(5),
                Some(start + chrono::Duration::minutes(8)),
            ),
            (
                later + chrono::Duration::minutes(1),
                Some(later + chrono::Duration::minutes(3)),
            ),
        ],
        now,
    );
    assert_eq!(history.epoch_started_at, start);
    assert_eq!(history.round_started_at, later);
    assert_eq!(history.previous_diff_hashes, ["hash"]);
    assert_eq!(history.trailing_failure_signatures, ["erro"]);
    assert_eq!(history.paused_in_epoch, chrono::Duration::minutes(5));
    assert_eq!(history.paused_in_round, chrono::Duration::minutes(2));
}

#[tokio::test]
async fn human_resumes_review_once_and_starts_new_epoch() {
    let temp = TempDir::new().unwrap();
    let bus: Arc<dyn EventBus> = Arc::new(SqliteBus::open(temp.path().join("octryx.db")).unwrap());
    let core = CoreService::with_clock(bus, Arc::new(SystemClock));
    let id = TaskId::new("T-REVIEW-RESUME").unwrap();
    core.create_task(task("T-REVIEW-RESUME")).await.unwrap();
    core.assign_task_from(
        id.clone(),
        Participant::Agent("worker-a".into()),
        Participant::Human,
        None,
    )
    .await
    .unwrap();
    core.start_task(id.clone(), None).await.unwrap();
    core.submit_task(
        id.clone(),
        Participant::Agent("worker-a".into()),
        "commit-test".into(),
        None,
    )
    .await
    .unwrap();
    core.begin_checking(id.clone(), "commit-test", None)
        .await
        .unwrap();
    core.record_checks_passed(
        id.clone(),
        &TaskChecksPayload {
            round: 1,
            commit: "commit-test".into(),
            results: vec![],
            scope_violations: vec![],
            sensitive_findings: vec![],
            diff_hash: "old".into(),
            failure_signature: None,
        },
        None,
    )
    .await
    .unwrap();
    core.escalate_task(
        id.clone(),
        &TaskGuardrailPayload {
            guardrail: "reviewer_unavailable".into(),
            reason: "espera".into(),
            round: 1,
        },
        None,
    )
    .await
    .unwrap();
    let before = core.get_task(&id).await.unwrap();
    core.resume_task_review(id.clone(), Some("retomar".into()))
        .await
        .unwrap();
    let after = core.get_task(&id).await.unwrap();
    assert_eq!(after.status, TaskStatus::Reviewing);
    assert_eq!(
        (after.round, after.rounds_total),
        (before.round, before.rounds_total)
    );
    let events = core.list_task_events(&id).await.unwrap();
    let event = events.last().unwrap();
    assert_eq!(event.event_type, "review_resumed");
    assert_eq!(event.source, Participant::Human);
    assert_eq!(event.payload["commit"], "commit-test");
    assert_eq!(event.payload["reason"], "retomar");
    let history = TaskEpochHistory::from_task_events(&events, before.created_at);
    assert_eq!(history.epoch_started_at, event.ts);
    assert_eq!(history.round_started_at, event.ts);
    assert!(history.previous_diff_hashes.is_empty());
    assert!(core.resume_task_review(id.clone(), None).await.is_err());
    let requests = core
        .list_events(
            &SubjectFilter::parse("requests.task.resume").unwrap(),
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(event.causation_id, Some(requests[0].id));
    assert_eq!(requests[1].payload["accepted"], false);
}

#[tokio::test]
async fn human_resume_accepts_escalated_and_blocked_with_new_round_epoch() {
    check_resume_from(TaskStatus::Escalated, "T-RESUME-E").await;
    check_resume_from(TaskStatus::Blocked, "T-RESUME-B").await;
}

async fn assert_resume_rejected_for_status(status: TaskStatus, id: &str) {
    let temp = TempDir::new().unwrap();
    let bus: Arc<dyn EventBus> = Arc::new(SqliteBus::open(temp.path().join("octryx.db")).unwrap());
    let core = CoreService::with_clock(bus, Arc::new(SystemClock));
    let task_id = TaskId::new(id).unwrap();
    core.create_task(task(id)).await.unwrap();
    core.assign_task_from(
        task_id.clone(),
        Participant::Agent("worker-a".to_string()),
        Participant::Human,
        None,
    )
    .await
    .unwrap();
    core.start_task(task_id.clone(), None).await.unwrap();
    if status == TaskStatus::Approved {
        core.submit_task(
            task_id.clone(),
            Participant::Agent("worker-a".to_string()),
            "approved-commit".to_string(),
            None,
        )
        .await
        .unwrap();
        core.begin_checking(task_id.clone(), "approved-commit", None)
            .await
            .unwrap();
        core.record_checks_passed(
            task_id.clone(),
            &TaskChecksPayload {
                round: 1,
                commit: "approved-commit".to_string(),
                results: Vec::new(),
                scope_violations: Vec::new(),
                sensitive_findings: Vec::new(),
                diff_hash: "approved-diff".to_string(),
                failure_signature: None,
            },
            None,
        )
        .await
        .unwrap();
        core.record_verdict_approved(
            task_id.clone(),
            &TaskVerdictPayload {
                round: 1,
                verdict: Verdict {
                    verdict: VerdictKind::Approved,
                    summary: "looks good".to_string(),
                    items: Vec::new(),
                },
                reviewer_profile: "reviewer".to_string(),
                attempts: 1,
            },
            None,
        )
        .await
        .unwrap();
    }

    let error = core
        .resume_task(task_id.clone(), Some("invalid request".to_string()))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains(&format!("{status:?}")),
        "{error}"
    );
    let requests = core
        .list_events(
            &SubjectFilter::parse("requests.task.resume").unwrap(),
            None,
            20,
        )
        .await
        .unwrap();
    let rejected = requests
        .iter()
        .find(|event| event.task_id.as_ref() == Some(&task_id))
        .unwrap();
    assert_eq!(rejected.payload["accepted"], false);
    assert_eq!(rejected.payload["error_kind"], "invalid_transition");
    assert!(
        rejected.payload["reason"]
            .as_str()
            .unwrap()
            .contains(&format!("{status:?}"))
    );
}

#[tokio::test]
async fn resume_rejects_in_progress_and_approved_with_audited_current_state() {
    assert_resume_rejected_for_status(TaskStatus::InProgress, "T-RESUME-IP").await;
    assert_resume_rejected_for_status(TaskStatus::Approved, "T-RESUME-APPROVED").await;
}

#[tokio::test]
async fn resume_runtime_instruction_reaches_worker_without_run_id_and_lead_without_worker() {
    let data_dir = TempDir::new().unwrap();
    let worker_dir = TempDir::new().unwrap();
    make_echo_profile(worker_dir.path());
    let lead_dir = TempDir::new().unwrap();
    make_echo_profile(lead_dir.path());
    let daemon = start_daemon(DaemonConfig {
        data_dir: data_dir.path().to_path_buf(),
        rebuild_projections: false,
    })
    .await
    .unwrap();
    let core = CoreService::with_clock(Arc::clone(daemon.bus()), Arc::new(SystemClock));

    let worker_id = SessionId::new("resume-worker").unwrap();
    daemon
        .sessions()
        .spawn(SessionSpawnParams {
            profile: "echo".to_string(),
            role: SessionRole::Worker,
            workdir: worker_dir.path().to_path_buf(),
            session_id: Some(worker_id.clone()),
            task_id: Some(TaskId::new("T-RESUME-WORKER").unwrap()),
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            cols: 80,
            rows: 24,
            managed_worktree: false,
            no_sandbox: false,
        })
        .await
        .unwrap();
    make_escalated(&core, "T-RESUME-WORKER", None, worker_id.as_str()).await;
    let worker_result = rpc_call(
        daemon.socket_path(),
        "task.resume",
        serde_json::json!({"task_id":"T-RESUME-WORKER", "reason":"worker resume test"}),
    )
    .await;
    assert!(worker_result.get("error").is_none(), "{worker_result:?}");
    wait_for_runtime_text(
        &daemon,
        &worker_id,
        "Task T-RESUME-WORKER reaberta pelo humano: worker resume test",
    )
    .await;
    let worker_events = daemon
        .bus()
        .list(
            &SubjectFilter::parse("msgs.resume-worker").unwrap(),
            Some(1),
            20,
        )
        .await
        .unwrap();
    assert!(worker_events.iter().any(|event| {
        event.event.source == Participant::Core
            && event.event.payload["body"]
                .as_str()
                .is_some_and(|body| body.contains("worker resume test"))
    }));

    let lead_id = SessionId::new("resume-lead").unwrap();
    daemon
        .sessions()
        .spawn(SessionSpawnParams {
            profile: "echo".to_string(),
            role: SessionRole::Lead,
            workdir: lead_dir.path().to_path_buf(),
            session_id: Some(lead_id.clone()),
            task_id: None,
            extra_args: Vec::new(),
            env: BTreeMap::new(),
            cols: 80,
            rows: 24,
            managed_worktree: false,
            no_sandbox: false,
        })
        .await
        .unwrap();
    let run_id = RunId::new("run-resume-lead").unwrap();
    make_escalated(&core, "T-RESUME-LEAD", Some(run_id), "exited-worker").await;
    let lead_result = rpc_call(
        daemon.socket_path(),
        "task.resume",
        serde_json::json!({"task_id":"T-RESUME-LEAD", "reason":"lead fallback test"}),
    )
    .await;
    assert!(lead_result.get("error").is_none(), "{lead_result:?}");
    wait_for_runtime_text(
        &daemon,
        &lead_id,
        "Task T-RESUME-LEAD reaberta pelo humano: lead fallback test",
    )
    .await;

    daemon.shutdown().await.unwrap();
}

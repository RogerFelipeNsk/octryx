use std::fs;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use octryx_core::{
    Event, EventBuilder, EventDraft, EventId, Limits, Message, MessageKind, Participant, RunId,
    Subject, SubjectFilter, Task, TaskId, TaskStatus, Verdict, VerdictKind, schemas,
};

fn valid_task() -> Task {
    Task {
        id: TaskId::new("TASK-7").unwrap(),
        run_id: Some(RunId::new("R1").unwrap()),
        parent: None,
        assignee: Some(Participant::agent("codex-1").unwrap()),
        repo: ".".to_string(),
        base_ref: "main".to_string(),
        base_ref_explicit: false,
        delivery: None,
        goal: "Adicionar retry exponencial no client HTTP".to_string(),
        context: Some("Timeouts intermitentes".to_string()),
        acceptance: vec!["retry com backoff exponencial".to_string()],
        allowed_paths: vec!["src/http/**".to_string()],
        checks: vec![],
        limits: Limits::default(),
    }
}

#[test]
fn newtypes_validate_on_constructor_and_deserialization() {
    // TaskId (E8: sem ponto, 1..=64, começa com alfanumérico)
    assert!(TaskId::new("TASK-7").is_ok());
    assert!(TaskId::new("a_1-B").is_ok());
    assert!(TaskId::new("").is_err());
    assert!(TaskId::new("TASK.7").is_err());
    assert!(TaskId::new("-TASK").is_err());
    assert!(TaskId::new("a".repeat(65)).is_err());
    assert!(serde_json::from_str::<TaskId>("\"TASK.7\"").is_err());
    assert!(serde_json::from_str::<TaskId>("\"TASK-7\"").is_ok());

    // RunId
    assert!(RunId::new("R1").is_ok());
    assert!(RunId::new("R.1").is_err());
    assert!(serde_json::from_str::<RunId>("\"\"").is_err());

    // EventId (ULID)
    let id = EventId::new();
    let json_id = serde_json::to_string(&id).unwrap();
    let parsed: EventId = serde_json::from_str(&json_id).unwrap();
    assert_eq!(parsed, id);
    assert!(EventId::parse("not-a-ulid").is_err());
    assert!(serde_json::from_str::<EventId>("\"01JD3K8...\"").is_err());

    // Participant
    assert_eq!(
        serde_json::from_str::<Participant>("\"core\"").unwrap(),
        Participant::Core
    );
    assert_eq!(
        serde_json::from_str::<Participant>("\"human\"").unwrap(),
        Participant::Human
    );
    assert_eq!(
        serde_json::from_str::<Participant>("\"codex-1\"").unwrap(),
        Participant::Agent("codex-1".to_string())
    );
    assert!(Participant::parse("bad.agent").is_err());
    assert!(Participant::agent("core").is_err());
    assert!(serde_json::from_str::<Participant>("\"bad agent\"").is_err());
}

#[test]
fn subject_and_filter_validation_and_matching() {
    // Construtores dos prefixos da §6 + advisories
    let run_id = RunId::new("R1").unwrap();
    let task_id = TaskId::new("TASK-7").unwrap();
    let p = Participant::agent("codex-1").unwrap();

    assert_eq!(
        Subject::run(&run_id, "started").unwrap().as_str(),
        "runs.R1.started"
    );
    assert_eq!(
        Subject::task(&task_id, "checks.failed").unwrap().as_str(),
        "tasks.TASK-7.checks.failed"
    );
    assert_eq!(
        Subject::agent("codex-1", "idle").unwrap().as_str(),
        "agents.codex-1.idle"
    );
    assert_eq!(Subject::msg(&p).unwrap().as_str(), "msgs.codex-1");
    assert_eq!(
        Subject::topic("api-contract", "updated").unwrap().as_str(),
        "topics.api-contract.updated"
    );
    assert_eq!(
        Subject::request("task.assign").unwrap().as_str(),
        "requests.task.assign"
    );
    assert_eq!(
        Subject::advisory("consumer.max_deliveries")
            .unwrap()
            .as_str(),
        "advisories.consumer.max_deliveries"
    );

    // Tokens vazios ou inválidos
    assert!(Subject::parse("").is_err());
    assert!(Subject::parse("tasks..created").is_err());
    assert!(Subject::parse(".tasks").is_err());
    assert!(Subject::parse("tasks.").is_err());
    assert!(Subject::parse("tasks.*.created").is_err());
    assert!(serde_json::from_str::<Subject>("\"tasks..created\"").is_err());

    // Filtros inválidos: '>' no meio, token vazio
    assert!(SubjectFilter::parse("tasks.>.created").is_err());
    assert!(SubjectFilter::parse("tasks..created").is_err());
    assert!(SubjectFilter::parse("").is_err());
    assert!(serde_json::from_str::<SubjectFilter>("\"tasks.>.created\"").is_err());

    let s_short = Subject::parse("tasks.TASK-7").unwrap();
    let s_exact = Subject::parse("tasks.TASK-7.created").unwrap();
    let s_long = Subject::parse("tasks.TASK-7.checks.failed").unwrap();

    // Casamento exato
    let f_exact = SubjectFilter::parse("tasks.TASK-7.created").unwrap();
    assert!(f_exact.matches(&s_exact));
    assert!(!f_exact.matches(&s_short));
    assert!(!f_exact.matches(&s_long));

    // Curinga '*'
    let f_star = SubjectFilter::parse("tasks.*.created").unwrap();
    assert!(f_star.matches(&s_exact));
    assert!(!f_star.matches(&s_short)); // filtro mais longo que o subject
    assert!(!f_star.matches(&s_long)); // filtro mais curto que o subject

    // Curinga '>' (um ou mais tokens no final)
    let f_gt = SubjectFilter::parse("tasks.TASK-7.>").unwrap();
    assert!(!f_gt.matches(&s_short)); // '>' requer pelo menos 1 token além do prefixo
    assert!(f_gt.matches(&s_exact));
    assert!(f_gt.matches(&s_long));

    let f_all = SubjectFilter::parse(">").unwrap();
    assert!(f_all.matches(&s_exact));
    assert!(f_all.matches(&s_short));
}

#[test]
fn task_validation_checks_every_rule_and_accumulates_errors() {
    assert!(valid_task().validate().is_ok());

    // Limites extremos válidos (max_rounds = 1 e 10; checks vazio permitido)
    let mut edge_ok = valid_task();
    edge_ok.limits = Limits {
        max_rounds: 1,
        max_minutes: 10,
        max_total_minutes: 10,
    };
    assert!(edge_ok.validate().is_ok());

    edge_ok.limits.max_rounds = 10;
    assert!(edge_ok.validate().is_ok());

    // Vários erros simultâneos
    let invalid = Task {
        id: TaskId::new("TASK-BAD").unwrap(),
        run_id: None,
        parent: None,
        assignee: None,
        repo: ".".to_string(),
        base_ref: "main".to_string(),
        base_ref_explicit: false,
        delivery: None,
        goal: "   ".to_string(),
        context: None,
        acceptance: vec!["".to_string()],
        allowed_paths: vec!["[invalid-glob".to_string()],
        checks: vec![],
        limits: Limits {
            max_rounds: 11,
            max_minutes: 0,
            max_total_minutes: 0,
        },
    };

    let err = invalid.validate().unwrap_err();
    let fields: Vec<&str> = err.errors.iter().map(|e| e.field.as_str()).collect();
    assert!(
        fields.contains(&"goal"),
        "esperado erro em goal: {fields:?}"
    );
    assert!(
        fields.contains(&"acceptance[0]"),
        "esperado erro em acceptance[0]: {fields:?}"
    );
    assert!(
        fields.contains(&"allowed_paths[0]"),
        "esperado erro em allowed_paths[0]: {fields:?}"
    );
    assert!(
        fields.contains(&"limits.max_rounds"),
        "esperado erro em limits.max_rounds: {fields:?}"
    );
    assert!(
        fields.contains(&"limits.max_minutes"),
        "esperado erro em limits.max_minutes: {fields:?}"
    );
    assert!(
        fields.contains(&"limits.max_total_minutes"),
        "esperado erro em limits.max_total_minutes: {fields:?}"
    );
    assert_eq!(err.errors.len(), 6);

    // Listas vazias + max_minutes > max_total_minutes + max_rounds = 0
    let mut invalid2 = valid_task();
    invalid2.acceptance.clear();
    invalid2.allowed_paths.clear();
    invalid2.limits = Limits {
        max_rounds: 0,
        max_minutes: 60,
        max_total_minutes: 30,
    };
    let err2 = invalid2.validate().unwrap_err();
    let fields2: Vec<&str> = err2.errors.iter().map(|e| e.field.as_str()).collect();
    assert!(fields2.contains(&"acceptance"));
    assert!(fields2.contains(&"allowed_paths"));
    assert!(fields2.contains(&"limits.max_rounds"));
    assert!(fields2.contains(&"limits.max_minutes"));
}

#[test]
fn deny_unknown_fields_on_input_types() {
    let bad_task = r#"{
        "id": "TASK-1",
        "goal": "ok",
        "acceptance": ["ok"],
        "allowed_paths": ["src/**"],
        "extra": 123
    }"#;
    assert!(serde_json::from_str::<Task>(bad_task).is_err());

    let bad_msg = r#"{
        "kind": "info",
        "to": "lead",
        "body": "oi",
        "unknown": true
    }"#;
    assert!(serde_json::from_str::<Message>(bad_msg).is_err());

    let bad_verdict = r#"{
        "verdict": "approved",
        "summary": "ok",
        "extra": []
    }"#;
    assert!(serde_json::from_str::<Verdict>(bad_verdict).is_err());

    let bad_draft = r#"{
        "subject": "tasks.TASK-1.created",
        "type": "created",
        "source": "forged-agent"
    }"#;
    // EventDraft não aceita source vindo de fora.
    assert!(serde_json::from_str::<EventDraft>(bad_draft).is_err());
}

#[test]
fn core_stamps_event_source_explicitly() {
    let ts = Utc.with_ymd_and_hms(2026, 11, 20, 13, 40, 0).unwrap();
    let id = EventId::new();
    let ev: Event = EventBuilder::new(
        Subject::task(&TaskId::new("TASK-7").unwrap(), "submitted").unwrap(),
        "submitted",
    )
    .task_id(TaskId::new("TASK-7").unwrap())
    .round(1)
    .build_with_source(Participant::Core, id, ts);

    assert_eq!(ev.source, Participant::Core);
    assert_eq!(ev.id, id);
    assert_eq!(ev.ts, ts);
}

#[test]
fn architecture_section_7_examples_deserialize() {
    let task_json = r#"{
      "id": "TASK-7",
      "run_id": "R1",
      "parent": null,
      "assignee": "codex-1",
      "repo": ".",
      "base_ref": "main",
      "goal": "Adicionar retry exponencial no client HTTP",
      "context": "Timeouts intermitentes no endpoint de colaboradores",
      "acceptance": [
        "retry com backoff exponencial e jitter, máx. 3 tentativas",
        "testes cobrindo sucesso após retry e falha definitiva",
        "sem mudança de interface pública"
      ],
      "allowed_paths": ["src/http/**", "tests/http/**"],
      "checks": ["cargo fmt --check", "cargo test http"],
      "limits": { "max_rounds": 3, "max_minutes": 45, "max_total_minutes": 120 }
    }"#;
    let task: Task = serde_json::from_str(task_json).unwrap();
    task.validate().unwrap();
    assert_eq!(task.id.as_str(), "TASK-7");

    // Exemplo de evento da §7 (causation_id completado de "01JD3K8..." para ULID válido).
    let event_json = r#"{
      "id": "01JD3K9X7Q8M2N4P6R8T0V2X4Z",
      "subject": "tasks.TASK-7.submitted",
      "type": "submitted",
      "run_id": "R1",
      "task_id": "TASK-7",
      "source": "codex-1",
      "round": 1,
      "correlation_id": null,
      "causation_id": "01JD3K8X7Q8M2N4P6R8T0V2X4Y",
      "depth": 3,
      "ts": "2026-11-20T10:40:00-03:00",
      "payload": { "commit": "a1b2c3d", "summary": "Retry implementado" }
    }"#;
    let event: Event = serde_json::from_str(event_json).unwrap();
    assert_eq!(event.subject.as_str(), "tasks.TASK-7.submitted");
    assert_eq!(event.ts.to_rfc3339(), "2026-11-20T13:40:00+00:00");

    let message_json = r#"{
      "kind": "question",
      "to": "lead",
      "body": "JWT ou sessão em cookie para a autenticação?",
      "refs": { "task_id": "TASK-7", "files": ["src/auth/mod.rs"] },
      "expects_reply": true
    }"#;
    let msg: Message = serde_json::from_str(message_json).unwrap();
    assert_eq!(msg.kind, MessageKind::Question);
    assert!(msg.expects_reply);

    let verdict_json = r#"{
      "verdict": "changes_requested",
      "summary": "Retry ok, falta teste de falha definitiva",
      "items": [
        {
          "file": "tests/http/client.rs",
          "issue": "Não cobre esgotamento das 3 tentativas",
          "severity": "high",
          "acceptance_ref": 1,
          "suggestion": "Adicionar caso com 3 falhas seguidas"
        }
      ]
    }"#;
    let verdict: Verdict = serde_json::from_str(verdict_json).unwrap();
    assert_eq!(verdict.verdict, VerdictKind::ChangesRequested);
    assert_eq!(verdict.items.len(), 1);
    assert_eq!(verdict.items[0].acceptance_ref, 1);

    assert!(TaskStatus::Approved.is_terminal());
    assert!(TaskStatus::Cancelled.is_terminal());
    assert!(!TaskStatus::InProgress.is_terminal());
}

#[test]
fn versioned_schemas_are_up_to_date() {
    let schemas_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("schemas");

    for (filename, generated) in schemas::generate_all().unwrap() {
        let path = schemas_dir.join(filename);
        let on_disk = fs::read_to_string(&path).unwrap_or_else(|err| {
            panic!(
                "falha ao ler {}: {err}. Execute `cargo run -p octryx-core --example gen-schemas`.",
                path.display()
            )
        });
        assert_eq!(
            on_disk, generated,
            "schema {} está desatualizado; execute `cargo run -p octryx-core --example gen-schemas`",
            filename
        );
    }
}

#[test]
fn base_ref_presence_is_kept_from_request_to_stored_contract() {
    #[derive(serde::Deserialize)]
    struct Request {
        #[serde(deserialize_with = "Task::deserialize_request")]
        task: Task,
    }
    let request = |extra: serde_json::Value| -> Result<Task, serde_json::Error> {
        let mut task = serde_json::json!({
            "id": "TASK-1", "goal": "g", "acceptance": ["a"], "allowed_paths": ["**"],
        });
        task.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value::<Request>(serde_json::json!({ "task": task })).map(|r| r.task)
    };

    let omitted = request(serde_json::json!({})).unwrap();
    assert_eq!(omitted.base_ref, "main");
    assert_eq!(omitted.requested_base_ref(), None);
    let explicit = request(serde_json::json!({"base_ref": "main"})).unwrap();
    assert_eq!(explicit.requested_base_ref(), Some("main"));
    // Quem pede não controla a marca.
    let forged = request(serde_json::json!({"base_ref_explicit": true})).unwrap();
    assert_eq!(forged.requested_base_ref(), None);
    assert!(request(serde_json::json!({"base_ref": null})).is_err());
    assert!(request(serde_json::json!({"desconhecido": 1})).is_err());

    for task in [&omitted, &explicit] {
        let stored: Task = serde_json::from_value(serde_json::to_value(task).unwrap()).unwrap();
        assert_eq!(&stored, task);
    }
    // O contrato gravado pela 0.1.3 trazia sempre `base_ref`, mesmo omitido no pedido.
    let mut legacy = serde_json::to_value(&omitted).unwrap();
    assert!(legacy.get("base_ref_explicit").is_none());
    legacy["base_ref"] = "main".into();
    let legacy: Task = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.requested_base_ref(), None);
}

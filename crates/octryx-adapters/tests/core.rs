//! Critérios de aceite da TASK-B1: materialização, fixture e detector genérico.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use octryx_adapters::{
    Adapter, AdapterError, AntigravityAdapter, ClaudeAdapter, CodexAdapter, Deduping, FileLocation,
    GenericAdapter, PlannedFile, SessionSpec, SpawnPlan, StateDetector, cleanup,
    comment_marker_line, explicit_shell, json_marker_field, materialize, replay, replay_path,
};
use octryx_core::{
    OscSequence, ScreenView, SessionId, SessionRole, SessionState, StateChange, StateSource,
};

fn spec(workdir: &Path, session_dir: &Path) -> SessionSpec {
    SessionSpec::new(
        SessionId::new("sess-1").unwrap(),
        SessionRole::Worker,
        workdir,
        session_dir,
        "octryx",
        "OCTRYX_SESSION_TOKEN",
    )
}

fn git_init(dir: &Path) {
    let status = Command::new("git")
        .args(["init", "--quiet", "-b", "main"])
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .expect("git init");
    assert!(status.success(), "git init falhou");
}

fn marked(session: &str, body: &str) -> String {
    format!("{}\n{body}\n", comment_marker_line(session))
}

struct CountingDetector {
    hits: Vec<String>,
}

impl StateDetector for CountingDetector {
    fn on_output(&mut self, bytes: &[u8]) -> Option<StateChange> {
        self.hits
            .push(format!("output:{}", String::from_utf8_lossy(bytes)));
        None
    }
    fn on_osc(&mut self, osc: &OscSequence) -> Option<StateChange> {
        self.hits.push(format!("osc:{}:{}", osc.code, osc.data));
        None
    }
    fn on_hook(&mut self, event: &octryx_adapters::HookEvent) -> Option<StateChange> {
        self.hits.push(format!(
            "hook:{}:{}:{}",
            event.harness,
            event.name,
            event.native_session_id.as_deref().unwrap_or("-")
        ));
        None
    }
    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange> {
        self.hits
            .push(format!("screen:{}:{}", screen.cursor().0, screen.text()));
        None
    }
    fn on_silence(&mut self, elapsed: Duration) -> Option<StateChange> {
        self.hits.push(format!("silence:{}", elapsed.as_millis()));
        None
    }
    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        self.hits.push(format!("exit:{code:?}"));
        None
    }
}

#[test]
fn materialize_refuses_user_file_and_cleanup_restores_exclude() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    let session_dir = tmp.path().join("session");
    fs::create_dir_all(&workdir).unwrap();
    git_init(&workdir);

    let exclude = workdir.join(".git/info/exclude");
    let original = "*.log\n.agents/user-kept.md\n";
    fs::write(&exclude, original).unwrap();
    fs::write(workdir.join("notes.txt"), "notas do usuário\n").unwrap();
    fs::create_dir_all(workdir.join(".agents")).unwrap();
    fs::write(workdir.join(".agents/user-kept.md"), "meu arquivo\n").unwrap();

    let spec = spec(&workdir, &session_dir);
    let session = spec.session_id.as_str();
    let plan = SpawnPlan {
        program: "sh".into(),
        args: vec!["-c".into(), "true".into()],
        env: Default::default(),
        files: vec![
            PlannedFile {
                location: FileLocation::Workdir,
                path: PathBuf::from(".agents/skills/ping.md"),
                contents: marked(session, "hello"),
                marker: true,
            },
            PlannedFile {
                location: FileLocation::SessionDir,
                path: PathBuf::from("nested/settings.json"),
                contents: format!("{{{}}}\n", json_marker_field(session)),
                marker: true,
            },
            PlannedFile {
                location: FileLocation::Workdir,
                path: PathBuf::from(".agents/plain.txt"),
                contents: "sem marcador\n".into(),
                marker: false,
            },
        ],
        git_exclude: vec![".agents/".into()],
        warnings: vec![],
    };

    materialize(&plan, &spec).unwrap();
    let mut marked_only = plan.clone();
    marked_only.files.retain(|file| file.marker);
    materialize(&marked_only, &spec).unwrap();
    let ours = workdir.join(".agents/skills/ping.md");
    assert_eq!(fs::read_to_string(&ours).unwrap(), marked(session, "hello"));
    assert!(session_dir.join("nested/settings.json").is_file());
    assert!(workdir.join(".agents/plain.txt").is_file());
    let with_block = fs::read_to_string(&exclude).unwrap();
    assert!(with_block.starts_with(original));
    assert!(with_block.contains("# BEGIN octryx sess-1\n.agents/\n# END octryx sess-1\n"));
    assert_eq!(with_block.matches("# BEGIN octryx sess-1").count(), 1);

    let mut clash = plan.clone();
    clash.files = vec![PlannedFile {
        location: FileLocation::Workdir,
        path: PathBuf::from("notes.txt"),
        contents: marked(session, "nope"),
        marker: true,
    }];
    let err = materialize(&clash, &spec).unwrap_err();
    assert!(matches!(err, AdapterError::UnmarkedOverwrite { .. }));
    assert!(matches!(
        materialize(&plan, &spec).unwrap_err(),
        AdapterError::UnmarkedOverwrite { .. }
    ));
    assert_eq!(
        fs::read_to_string(workdir.join("notes.txt")).unwrap(),
        "notas do usuário\n"
    );

    let updated = marked(session, "hello again");
    let mut again = plan.clone();
    again.files.retain(|file| file.marker);
    again.files[0].contents = updated.clone();
    materialize(&again, &spec).unwrap();
    assert_eq!(fs::read_to_string(&ours).unwrap(), updated);

    cleanup(&again, &spec).unwrap();
    assert!(!ours.exists());
    assert!(!workdir.join(".agents/skills").exists());
    assert_eq!(
        fs::read_to_string(workdir.join(".agents/user-kept.md")).unwrap(),
        "meu arquivo\n"
    );
    assert!(workdir.join(".agents").is_dir());
    assert!(!session_dir.join("nested/settings.json").exists());
    assert!(!session_dir.join("nested").exists());
    assert!(session_dir.is_dir());
    assert_eq!(fs::read_to_string(&exclude).unwrap(), original);
    assert!(workdir.join(".agents/plain.txt").is_file());
    cleanup(&plan, &spec).unwrap();
    assert!(workdir.join(".agents/plain.txt").is_file());
}

#[test]
fn materialize_refuses_unmarked_contents_and_path_escape() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("repo");
    fs::create_dir_all(&workdir).unwrap();
    git_init(&workdir);
    let spec = spec(&workdir, &tmp.path().join("session"));
    let plan = SpawnPlan {
        program: "sh".into(),
        args: vec![],
        env: Default::default(),
        files: vec![PlannedFile {
            location: FileLocation::Workdir,
            path: PathBuf::from("owned.md"),
            contents: "sem marcador\n".into(),
            marker: true,
        }],
        git_exclude: vec![],
        warnings: vec![],
    };
    assert!(matches!(
        materialize(&plan, &spec).unwrap_err(),
        AdapterError::MissingMarker { .. }
    ));
    assert!(!workdir.join("owned.md").exists());

    let mut escape = plan.clone();
    escape.files[0].contents = marked("sess-1", "x");
    escape.files[0].path = PathBuf::from("../fora.md");
    assert!(matches!(
        materialize(&escape, &spec).unwrap_err(),
        AdapterError::PathEscape { .. }
    ));
    assert!(!tmp.path().join("fora.md").exists());
}

#[test]
fn exclude_block_follows_linked_worktree_gitdir() {
    let tmp = tempfile::tempdir().unwrap();
    let workdir = tmp.path().join("wt");
    let gitdir = tmp.path().join("gitdir");
    fs::create_dir_all(&workdir).unwrap();
    fs::create_dir_all(gitdir.join("info")).unwrap();
    let exclude = gitdir.join("info/exclude");
    fs::write(&exclude, "# local\n").unwrap();
    fs::write(
        workdir.join(".git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();

    let spec = spec(&workdir, &tmp.path().join("session"));
    let plan = SpawnPlan {
        program: "sh".into(),
        args: vec![],
        env: Default::default(),
        files: vec![],
        git_exclude: vec![".agents/".into()],
        warnings: vec![],
    };
    materialize(&plan, &spec).unwrap();
    let text = fs::read_to_string(&exclude).unwrap();
    assert!(text.contains("# BEGIN octryx sess-1"));
    assert!(!workdir.join(".git/info/exclude").exists());
    cleanup(&plan, &spec).unwrap();
    assert_eq!(fs::read_to_string(&exclude).unwrap(), "# local\n");
}

#[test]
fn generic_fixture_goes_idle_busy_idle_without_repeating() {
    let adapter = GenericAdapter::new(
        "sh",
        r"(?m)\$$",
        Some(r"Allow\?"),
        Duration::from_millis(1000),
    )
    .unwrap();
    assert_eq!(adapter.id(), "pty-generic");
    assert!(adapter.version_args().is_empty());
    assert!(adapter.check_version("qualquer").warning.is_none());

    let spec = spec(Path::new("/tmp"), Path::new("/tmp"));
    let plan = adapter.prepare(&spec).unwrap();
    assert_eq!(plan.program, "sh");
    assert!(plan.files.is_empty());
    assert!(plan.env.is_empty());
    assert!(!plan.warnings.is_empty());

    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/pty-generic/idle-busy-idle.jsonl");
    let mut detector = adapter.detector(&spec);
    let changes = replay_path(&mut *detector, &path).unwrap();
    let states: Vec<_> = changes.iter().map(|change| change.state).collect();
    assert_eq!(
        states,
        vec![SessionState::Idle, SessionState::Busy, SessionState::Idle]
    );
    assert_eq!(changes[0].source, StateSource::Screen);
    assert_eq!(changes[2].source, StateSource::Silence);

    let mut detector = adapter.detector(&spec);
    let first = detector.on_screen(&Lines(&["ready", "$"])).unwrap();
    assert_eq!(first.state, SessionState::Idle);
    assert!(detector.on_screen(&Lines(&["ready", "$"])).is_none());
    let busy = detector.on_output(b"mais").unwrap();
    assert_eq!(busy.state, SessionState::Busy);
    assert!(detector.on_output(b"de novo").is_none());

    let attention = detector.on_screen(&Lines(&["Allow?"])).unwrap();
    assert_eq!(attention.state, SessionState::NeedsAttention);
    assert!(detector.on_silence(Duration::from_secs(5)).is_none());
    assert!(detector.on_output(b"redraw").is_none());
    let idle = detector.on_screen(&Lines(&["$"])).unwrap();
    assert_eq!(idle.state, SessionState::Idle);
    let exited = detector.on_exit(Some(0)).unwrap();
    assert_eq!(exited.state, SessionState::Exited { code: Some(0) });
    assert_eq!(exited.source, StateSource::Process);
    assert!(detector.on_exit(Some(0)).is_none());
}

#[test]
fn generic_permission_looks_at_cursor_or_tail_not_the_whole_screen() {
    let adapter = GenericAdapter::new(
        "sh",
        r"(?m)\$$",
        Some(r"Allow\?"),
        Duration::from_millis(1000),
    )
    .unwrap();
    let spec = spec(Path::new("/tmp"), Path::new("/tmp"));
    let mut detector = adapter.detector(&spec);
    let attention = detector
        .on_screen(&CursorLines {
            lines: &["Allow? [y/n]", "fake> "],
            cursor: (1, 6),
        })
        .unwrap();
    assert_eq!(attention.state, SessionState::NeedsAttention);

    let idle = detector
        .on_screen(&CursorLines {
            lines: &[
                "Allow? [y/n]",
                "fake> y",
                "working: y",
                "output 1",
                "output 2",
                "output 3",
                "output 4",
                "output 5",
                "output 6",
                "$",
            ],
            cursor: (9, 1),
        })
        .unwrap();
    assert_eq!(idle.state, SessionState::Idle);
}

#[test]
fn deduping_compares_only_the_state() {
    struct SameIdleThenBusy;

    impl StateDetector for SameIdleThenBusy {
        fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
            Some(StateChange {
                state: SessionState::Idle,
                source: StateSource::Osc,
                detail: "osc idle".into(),
            })
        }
        fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
            None
        }
        fn on_screen(&mut self, _screen: &dyn ScreenView) -> Option<StateChange> {
            Some(StateChange {
                state: SessionState::Idle,
                source: StateSource::Hook,
                detail: "hook idle".into(),
            })
        }
        fn on_hook(&mut self, _event: &octryx_adapters::HookEvent) -> Option<StateChange> {
            None
        }
        fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
            None
        }
        fn on_exit(&mut self, _code: Option<i32>) -> Option<StateChange> {
            Some(StateChange {
                state: SessionState::Busy,
                source: StateSource::Process,
                detail: "busy".into(),
            })
        }
    }

    let mut detector = Deduping::new(SameIdleThenBusy);
    let first = detector.on_output(b"x").unwrap();
    assert_eq!(first.state, SessionState::Idle);
    assert_eq!(first.source, StateSource::Osc);
    assert!(detector.on_screen(&Lines(&["x"])).is_none());
    let busy = detector.on_exit(None).unwrap();
    assert_eq!(busy.state, SessionState::Busy);
}

#[test]
fn resume_args_match_installed_clis() {
    assert_eq!(
        ClaudeAdapter::new().resume_args("sess-native"),
        Some(vec!["--resume".into(), "sess-native".into()])
    );
    assert_eq!(ClaudeAdapter::new().resume_args(""), None);
    assert_eq!(
        CodexAdapter::new().resume_args("thread-native"),
        Some(vec!["resume".into(), "thread-native".into()])
    );
    assert_eq!(
        AntigravityAdapter::new().resume_args("conv-native"),
        Some(vec!["--conversation".into(), "conv-native".into()])
    );
    let generic = GenericAdapter::new("sh", r"(?m)\$$", None, Duration::from_secs(1)).unwrap();
    assert_eq!(generic.resume_args("x"), None);
}

#[test]
fn three_adapters_set_explicit_shell() {
    let tmp = tempfile::tempdir().unwrap();
    let spec = spec(tmp.path(), &tmp.path().join("session"));
    let expected = explicit_shell();
    for plan in [
        ClaudeAdapter::new().prepare(&spec).unwrap(),
        CodexAdapter::new().prepare(&spec).unwrap(),
        AntigravityAdapter::new().prepare(&spec).unwrap(),
    ] {
        assert_eq!(
            plan.env.get("SHELL").map(String::as_str),
            Some(expected.as_str())
        );
        assert_eq!(
            plan.env.get("OCTRYX_SESSION_TOKEN").map(String::as_str),
            Some("")
        );
    }
}

#[test]
fn replay_parses_each_kind_and_reports_the_line() {
    let fixture = r#"# comentário
{"t_ms":0,"kind":"output","data":"abc"}

{"t_ms":1,"kind":"osc","data":{"code":7501,"data":"state=idle"}}
{"t_ms":2,"kind":"hook","data":{"harness":"claude","name":"Stop","payload":{"session_id":"abc"}}}
{"t_ms":3,"kind":"screen","data":{"text":"oi","cursor":[2,4]}}
{"t_ms":4,"kind":"silence","data":250}
{"t_ms":5,"kind":"exit","data":{"code":null}}
{"t_ms":6,"kind":"nope","data":null}
"#;
    let mut detector = CountingDetector { hits: Vec::new() };
    let err = replay(&mut detector, fixture).unwrap_err();
    match err {
        AdapterError::InvalidFixture { line, reason } => {
            assert_eq!(line, 9);
            assert!(reason.contains("nope"), "{reason}");
        }
        other => panic!("erro inesperado: {other}"),
    }
    assert_eq!(
        detector.hits,
        vec![
            "output:abc".to_string(),
            "osc:7501:state=idle".to_string(),
            "hook:claude-code:Stop:abc".to_string(),
            "screen:2:oi".to_string(),
            "silence:250".to_string(),
            "exit:None".to_string(),
        ]
    );
}

struct Lines(&'static [&'static str]);

impl ScreenView for Lines {
    fn size(&self) -> (u16, u16) {
        (80, u16::try_from(self.0.len()).unwrap_or(u16::MAX))
    }
    fn row_text(&self, row: u16) -> String {
        self.0
            .get(usize::from(row))
            .copied()
            .unwrap_or("")
            .to_string()
    }
    fn cursor(&self) -> (u16, u16) {
        (0, 0)
    }
}

struct CursorLines {
    lines: &'static [&'static str],
    cursor: (u16, u16),
}

impl ScreenView for CursorLines {
    fn size(&self) -> (u16, u16) {
        (80, u16::try_from(self.lines.len()).unwrap_or(u16::MAX))
    }
    fn row_text(&self, row: u16) -> String {
        self.lines
            .get(usize::from(row))
            .copied()
            .unwrap_or("")
            .to_string()
    }
    fn cursor(&self) -> (u16, u16) {
        self.cursor
    }
}

struct Rows(Vec<String>);

impl ScreenView for Rows {
    fn size(&self) -> (u16, u16) {
        (80, 24)
    }
    fn row_text(&self, row: u16) -> String {
        self.0.get(usize::from(row)).cloned().unwrap_or_default()
    }
    fn cursor(&self) -> (u16, u16) {
        (u16::try_from(self.0.len()).unwrap_or(0), 0)
    }
}

/// O git 2.5x imprime este erro ao commitar num worktree com o `.git` principal protegido.
#[test]
fn generic_permission_denied_error_is_not_a_permission_prompt() {
    let adapter = GenericAdapter::new(
        "sh",
        r"(?m)[$#>❯]\s*$",
        Some(r"(?i)permission|Allow\?|confirm"),
        Duration::from_millis(1000),
    )
    .unwrap();
    let spec = spec(Path::new("/tmp"), Path::new("/tmp"));
    let state = |text: &str| {
        let rows = text.lines().map(str::to_string).collect();
        adapter
            .detector(&spec)
            .on_screen(&Rows(rows))
            .map(|change| change.state)
    };
    let error = "error: Unable to create '/repo/.git/packed-refs.lock': ";
    for denied in [
        "Permission denied",
        "Permiss\nion denied",
        "Permission\ndenied",
    ] {
        assert_eq!(
            state(&format!("$ {error}{denied}")),
            Some(SessionState::Busy)
        );
        assert_eq!(
            state(&format!("{error}{denied}\n$ ")),
            Some(SessionState::Idle)
        );
        // Um pedido de verdade depois do erro continua valendo.
        assert_eq!(
            state(&format!("{error}{denied}\nThis needs your permission")),
            Some(SessionState::NeedsAttention)
        );
    }
    assert_eq!(
        state("Permission required to run rm"),
        Some(SessionState::NeedsAttention)
    );
}

#[test]
fn generic_default_permission_requires_an_explicit_request_or_opposing_options() {
    let adapter = GenericAdapter::new(
        "fake",
        r"(?m)[$#>❯]\s*$",
        Some(GenericAdapter::DEFAULT_PERMISSION),
        Duration::from_secs(1),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let spec = spec(dir.path(), dir.path());
    for rows in [
        "Allow? [y/n]",
        "Do you want to proceed?",
        "Press enter to confirm or esc to cancel",
        "This needs your permission",
        "Permission required to run rm",
        "Allow / Deny",
        "❯ 1. Allow once\n  2. Always allow\n  3. Deny",
        "1) Yes, approve\n2) No, reject",
    ] {
        let screen = Rows(rows.lines().map(str::to_owned).collect());
        let mut detector = adapter.detector(&spec);
        for next in ["executando", "$"] {
            let request = detector.on_screen(&screen).unwrap();
            assert_eq!(request.state, SessionState::NeedsAttention, "{rows}");
            assert!(detector.on_output(b"redraw").is_none());
            assert!(detector.on_silence(Duration::from_secs(60)).is_none());
            assert!(detector.on_screen(&screen).is_none());
            let resumed = detector.on_screen(&Rows(vec![next.to_owned()])).unwrap();
            assert_eq!(
                resumed.state,
                if next == "$" {
                    SessionState::Idle
                } else {
                    SessionState::Busy
                }
            );
        }
    }

    let distant = CursorLines {
        lines: &[
            "Allow once",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
            "Deny",
            "",
            "",
            "",
            "",
            "",
            "",
            "",
        ],
        cursor: (0, 0),
    };
    assert_eq!(
        adapter.detector(&spec).on_screen(&distant).unwrap().state,
        SessionState::Busy
    );

    for rows in [
        "Permission denied",
        "Permiss\nion denied",
        "Permission granted",
        "confirm changes in the docs",
        "Esc to cancel",
        "Log: Allow / Deny",
        "1. Allow once",
        "2. Reject",
        "1. Allow once\nlog\nlog\nlog\n2. Reject",
        "Allow once\n$",
        "Allow? [y/n]\n$",
        "Allow once\nDeny\n$",
    ] {
        let screen = Rows(rows.lines().map(str::to_owned).collect());
        let state = adapter.detector(&spec).on_screen(&screen).unwrap().state;
        assert_ne!(state, SessionState::NeedsAttention, "{rows}");
    }
}

#[test]
fn generic_osc_permission_survives_prompt_redraw_until_resumed() {
    let adapter = GenericAdapter::new(
        "fake",
        r"(?m)[$#>❯]\s*$",
        Some(GenericAdapter::DEFAULT_PERMISSION),
        Duration::from_secs(1),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut detector = adapter.detector(&spec(dir.path(), dir.path()));
    let signal = |data: &str| OscSequence {
        code: 7501,
        data: data.into(),
    };
    assert_eq!(
        detector
            .on_osc(&signal("state=blocked:kind=permission"))
            .unwrap()
            .state,
        SessionState::NeedsAttention
    );
    assert!(
        detector
            .on_screen(&Lines(&["Allow? [y/n]", "fake> "]))
            .is_none()
    );
    assert!(detector.on_silence(Duration::from_secs(3)).is_none());
    assert_eq!(
        detector.on_osc(&signal("state=working")).unwrap().state,
        SessionState::Busy
    );
    assert_eq!(
        detector.on_screen(&Lines(&["fake> "])).unwrap().state,
        SessionState::Idle
    );
}

//! TASK-B1: `on_startup_screen` com fixtures de telas reais sanitizadas.

use std::fs;
use std::path::PathBuf;

use octryx_adapters::{Adapter, AntigravityAdapter, ClaudeAdapter, CodexAdapter, SessionSpec};
use octryx_core::{ScreenView, SessionId, SessionRole, StartupDialogKind};

fn spec() -> SessionSpec {
    SessionSpec::new(
        SessionId::new("sess-1").unwrap(),
        SessionRole::Worker,
        "/tmp/project",
        "/tmp/session",
        "octryx",
        "OCTRYX_SESSION_TOKEN",
    )
}

fn load_screen(name: &str) -> FileScreen {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/startup")
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
    let rows: Vec<String> = if text.is_empty() {
        vec![String::new()]
    } else {
        text.lines().map(str::to_string).collect()
    };
    let cursor_row = u16::try_from(rows.len().saturating_sub(1)).unwrap_or(0);
    FileScreen {
        rows,
        cursor: (cursor_row, 0),
    }
}

struct FileScreen {
    rows: Vec<String>,
    cursor: (u16, u16),
}

impl ScreenView for FileScreen {
    fn size(&self) -> (u16, u16) {
        let cols = self
            .rows
            .iter()
            .map(|row| row.chars().count())
            .max()
            .unwrap_or(1);
        (
            u16::try_from(cols.max(1)).unwrap_or(u16::MAX),
            u16::try_from(self.rows.len().max(1)).unwrap_or(u16::MAX),
        )
    }

    fn row_text(&self, row: u16) -> String {
        self.rows.get(usize::from(row)).cloned().unwrap_or_default()
    }

    fn cursor(&self) -> (u16, u16) {
        self.cursor
    }
}

#[test]
fn claude_recognizes_folder_trust_and_ignores_idle() {
    let spec = spec();
    let mut detector = ClaudeAdapter::new().detector(&spec);
    let dialog = detector
        .on_startup_screen(&load_screen("claude-folder-trust.txt"))
        .expect("modal de confiança do Claude");
    assert_eq!(dialog.kind, StartupDialogKind::FolderTrust);
    assert_eq!(dialog.response, b"\x1b[B\r");
    assert!(dialog.detail.contains("Quick safety check"));
    assert!(
        detector
            .on_startup_screen(&load_screen("claude-idle.txt"))
            .is_none()
    );
}

#[test]
fn claude_recognizes_repository_trust() {
    let mut detector = ClaudeAdapter::new().detector(&spec());
    let dialog = detector
        .on_startup_screen(&load_screen("claude-repository-trust.txt"))
        .expect("modal de confiança no repositório");
    assert_eq!(dialog.kind, StartupDialogKind::FolderTrust);
    assert_eq!(dialog.response, b"\x1b[B\r");
}

#[test]
fn claude_recognizes_folder_wording_of_the_repository_trust() {
    // O 2.1.356 pergunta "Trust this folder?" com o mesmo layout e "No, exit" como padrão.
    let mut screen = load_screen("claude-repository-trust.txt");
    for row in &mut screen.rows {
        *row = row.replace("Trust this repository?", "Trust this folder?");
    }
    let mut detector = ClaudeAdapter::new().detector(&spec());
    let dialog = detector.on_startup_screen(&screen).expect("modal");
    assert_eq!(dialog.kind, StartupDialogKind::FolderTrust);
    assert_eq!(dialog.response, b"\x1b[B\r");
}

#[test]
fn codex_recognizes_update_then_folder_trust_and_ignores_idle() {
    let spec = spec();
    let mut detector = CodexAdapter::new().detector(&spec);
    let update = detector
        .on_startup_screen(&load_screen("codex-update-available.txt"))
        .expect("modal de atualização do Codex");
    assert_eq!(update.kind, StartupDialogKind::UpdateAvailable);
    assert_eq!(update.response, b"\x1b");
    let trust = detector
        .on_startup_screen(&load_screen("codex-folder-trust.txt"))
        .expect("modal de confiança do Codex");
    assert_eq!(trust.kind, StartupDialogKind::FolderTrust);
    assert_eq!(trust.response, b"\r");
    assert!(
        detector
            .on_startup_screen(&load_screen("codex-idle.txt"))
            .is_none()
    );
}

#[test]
fn agy_recognizes_folder_trust_and_announcement_and_ignores_idle() {
    let spec = spec();
    let mut detector = AntigravityAdapter::new().detector(&spec);
    let trust = detector
        .on_startup_screen(&load_screen("agy-folder-trust.txt"))
        .expect("modal de confiança do agy");
    assert_eq!(trust.kind, StartupDialogKind::FolderTrust);
    assert_eq!(trust.response, b"\r");
    let announcement = detector
        .on_startup_screen(&load_screen("agy-announcement.txt"))
        .expect("anúncio do agy");
    assert_eq!(announcement.kind, StartupDialogKind::Announcement);
    assert_eq!(announcement.response, b"\x1b");
    assert!(
        detector
            .on_startup_screen(&load_screen("agy-idle.txt"))
            .is_none()
    );
}

//! Adapter `pty-generic`: prompt e permissão por regex, silêncio devolve `Idle`.
//!
//! Não injeta hooks nem MCP. A sequência típica num fixture é prompt na tela
//! (`Idle`), bytes de saída (`Busy`) e silêncio acima do limiar (`Idle`).
//! Um diálogo que casa a regex de permissão **no rodapé ou na região do cursor**
//! vira `NeedsAttention` e o silêncio não o derruba.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use octryx_core::{OscSequence, ScreenView, SessionState, StateChange, StateSource};
use regex::Regex;
use tracing::debug;

use crate::adapter::{Adapter, VersionCheck};
use crate::detect::{Deduping, StateDetector};
use crate::error::AdapterError;
use crate::hook::HookEvent;
use crate::plan::SpawnPlan;
use crate::spec::SessionSpec;

/// Configuração do adapter genérico.
#[derive(Debug, Clone)]
pub struct GenericAdapter {
    program: String,
    prompt: Regex,
    permission: Option<Regex>,
    silence_after: Duration,
}

impl GenericAdapter {
    /// `prompt` casa o texto inteiro da tela. `permission` só as últimas linhas
    /// e a região do cursor, para um "Allow?" antigo acima do prompt não prender
    /// a sessão em `NeedsAttention`. `silence_after` é o tempo mínimo sem saída
    /// para voltar a `Idle`.
    pub fn new(
        program: impl Into<String>,
        prompt: &str,
        permission: Option<&str>,
        silence_after: Duration,
    ) -> Result<Self, AdapterError> {
        let program = program.into();
        if program.is_empty() {
            return Err(AdapterError::InvalidAdapter {
                reason: "programa do pty-generic vazio".to_string(),
            });
        }
        Ok(Self {
            program,
            prompt: Regex::new(prompt)?,
            permission: permission.map(Regex::new).transpose()?,
            silence_after,
        })
    }
}

impl Adapter for GenericAdapter {
    fn id(&self) -> &str {
        "pty-generic"
    }

    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        debug!(
            session = %spec.session_id,
            role = ?spec.role,
            bin = %spec.octryx_bin.display(),
            timeout_secs = spec.mcp_timeout_secs,
            native = spec.native_session_id.as_deref().unwrap_or(""),
            "plano pty-generic"
        );
        Ok(SpawnPlan {
            program: self.program.clone(),
            args: spec.extra_args.clone(),
            env: BTreeMap::new(),
            files: Vec::new(),
            git_exclude: Vec::new(),
            warnings: vec![
                format!(
                    "pty-generic não injeta hooks nem MCP; o launcher precisa definir {} no ambiente do processo",
                    spec.token_env
                ),
                "detecção só por regex de tela e por silêncio".to_string(),
            ],
        })
    }

    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        debug!(session = %spec.session_id, "detector pty-generic");
        Box::new(Deduping::new(GenericDetector {
            prompt: self.prompt.clone(),
            permission: self.permission.clone(),
            silence_after: self.silence_after,
            state: None,
        }))
    }

    fn version_args(&self) -> &'static [&'static str] {
        &[]
    }

    fn check_version(&self, _output: &str) -> VersionCheck {
        VersionCheck::not_applicable()
    }
}

/// Quantas linhas em volta do cursor / no rodapé entram na regex de permissão.
const PERMISSION_WINDOW: u16 = 8;

/// Mensagem de erro de programas ("... Permission denied"), que não é um pedido de permissão.
/// Aceita a quebra de linha da tela no meio do texto.
static PERMISSION_DENIED: LazyLock<Regex> = LazyLock::new(|| {
    let word = |w: &str| w.chars().map(String::from).collect::<Vec<_>>().join(r"\n?");
    Regex::new(&format!(r"(?i){}\s*{}", word("permission"), word("denied")))
        .expect("regex constante válida")
});

fn permission_region(screen: &dyn ScreenView) -> String {
    let (_, rows) = screen.size();
    if rows == 0 {
        return String::new();
    }
    let (crow, _) = screen.cursor();
    let last_start = rows.saturating_sub(PERMISSION_WINDOW);
    let cursor_start = crow.saturating_sub(PERMISSION_WINDOW.saturating_sub(1));
    (0..rows)
        .filter(|row| *row >= last_start || (*row >= cursor_start && *row <= crow))
        .map(|row| screen.row_text(row))
        .collect::<Vec<_>>()
        .join("\n")
}

struct GenericDetector {
    prompt: Regex,
    permission: Option<Regex>,
    silence_after: Duration,
    state: Option<SessionState>,
}

impl GenericDetector {
    fn exited(&self) -> bool {
        matches!(self.state, Some(SessionState::Exited { .. }))
    }

    fn needs_attention(&self) -> bool {
        matches!(self.state, Some(SessionState::NeedsAttention))
    }

    fn emit(
        &mut self,
        state: SessionState,
        source: StateSource,
        detail: String,
    ) -> Option<StateChange> {
        self.state = Some(state);
        Some(StateChange {
            state,
            source,
            detail,
        })
    }
}

impl StateDetector for GenericDetector {
    fn on_output(&mut self, bytes: &[u8]) -> Option<StateChange> {
        if self.exited() || self.needs_attention() {
            return None;
        }
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return None;
        }
        self.emit(
            SessionState::Busy,
            StateSource::Screen,
            "saída do terminal".to_string(),
        )
    }

    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }

    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange> {
        if self.exited() {
            return None;
        }
        let text = screen.text();
        if let Some(permission) = &self.permission
            && permission.is_match(&PERMISSION_DENIED.replace_all(&permission_region(screen), ""))
        {
            let detail = format!("permissão /{}/", permission.as_str());
            return self.emit(SessionState::NeedsAttention, StateSource::Screen, detail);
        }
        if self.prompt.is_match(&text) {
            let detail = format!("prompt /{}/", self.prompt.as_str());
            return self.emit(SessionState::Idle, StateSource::Screen, detail);
        }
        if !self.needs_attention() && text.chars().any(|ch| !ch.is_whitespace()) {
            return self.emit(
                SessionState::Busy,
                StateSource::Screen,
                "tela sem prompt".to_string(),
            );
        }
        None
    }

    fn on_hook(&mut self, _event: &HookEvent) -> Option<StateChange> {
        None
    }

    fn on_silence(&mut self, elapsed: Duration) -> Option<StateChange> {
        if self.exited() || self.needs_attention() || elapsed < self.silence_after {
            return None;
        }
        self.emit(
            SessionState::Idle,
            StateSource::Silence,
            format!("silêncio de {}ms", elapsed.as_millis()),
        )
    }

    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        let detail = match code {
            Some(code) => format!("exit {code}"),
            None => "exit".to_string(),
        };
        self.emit(SessionState::Exited { code }, StateSource::Process, detail)
    }
}

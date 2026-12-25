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
    /// Pedidos explícitos ou menu com opções opostas. Palavras soltas em logs
    /// ("permission", "confirm") e um rodapé "Esc to cancel" não bastam.
    pub const DEFAULT_PERMISSION: &'static str = concat!(
        r"(?im)^[ \t│┃>❯]*(",
        r"allow\?|do you want to proceed\?|confirm\?|",
        r"permission (?:required|request)\b|requesting permission for\b|",
        r"[\w.-]+ needs your permission\b|",
        r"(?:press )?enter to confirm[^\n]*esc to cancel\b|",
        r"(?:allow|approve)\b[ \t]*(?:/|\|)[ \t]*(?:deny|reject)\b|",
        r"(?:\d+[.)] *)?(?:yes, *)?(?:allow|approve)(?: once| for this session)?[ \t│┃]*$",
        r"(?:\n[^\n]*){0,2}\n[ \t│┃>❯]*(?:\d+[.)] *)?(?:no, *)?(?:deny|reject)\b",
        r")",
    );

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
                "detecção por tela, silêncio e bloqueio de permissão OSC 7501".to_string(),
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
            osc_blocked: false,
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

fn permission_visible(screen: &dyn ScreenView, permission: &Regex, prompt: &Regex) -> bool {
    let (_, rows) = screen.size();
    let (crow, _) = screen.cursor();
    let cursor_end = crow.saturating_add(1).min(rows);
    let tail = rows.saturating_sub(PERMISSION_WINDOW);
    let start = cursor_end.saturating_sub(PERMISSION_WINDOW);
    // Não forme um menu juntando opções de regiões distantes.
    let regions = if cursor_end < tail {
        [start..cursor_end, tail..rows]
    } else {
        [start..rows, rows..rows]
    };
    regions.into_iter().any(|region| {
        if region.is_empty() {
            return false;
        }
        let text = region
            .map(|row| screen.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        let text = PERMISSION_DENIED.replace_all(&text, "");
        // Um novo prompt abaixo do pedido indica que a interação já terminou.
        let last_prompt = prompt.find_iter(&text).last().map_or(0, |m| m.start());
        permission.find_iter(&text).any(|m| m.end() > last_prompt)
    })
}

struct GenericDetector {
    prompt: Regex,
    permission: Option<Regex>,
    silence_after: Duration,
    state: Option<SessionState>,
    osc_blocked: bool,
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

    fn on_osc(&mut self, osc: &OscSequence) -> Option<StateChange> {
        if self.exited() || osc.code != 7501 {
            return None;
        }
        // O cliente pode redesenhar o prompt enquanto aguarda uma decisão.
        let state = match crate::codex::osc_fields(&osc.data) {
            ("blocked", Some("permission")) => SessionState::NeedsAttention,
            ("working", _) if self.osc_blocked => SessionState::Busy,
            ("idle" | "done" | "clear", _) if self.osc_blocked => SessionState::Idle,
            _ => return None,
        };
        self.osc_blocked = state == SessionState::NeedsAttention;
        self.emit(state, StateSource::Osc, "permissão OSC 7501".into())
    }

    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange> {
        if self.exited() || self.osc_blocked {
            return None;
        }
        let text = screen.text();
        if let Some(permission) = &self.permission
            && permission_visible(screen, permission, &self.prompt)
        {
            let detail = "pedido de permissão na tela".to_string();
            return self.emit(SessionState::NeedsAttention, StateSource::Screen, detail);
        }
        if self.prompt.is_match(&text) {
            let detail = format!("prompt /{}/", self.prompt.as_str());
            return self.emit(SessionState::Idle, StateSource::Screen, detail);
        }
        // Uma tela preenchida após fechar o modal pode mostrar a execução
        // em andamento, sem prompt. Bytes isolados ou silêncio não bastam.
        if text.chars().any(|ch| !ch.is_whitespace()) {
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

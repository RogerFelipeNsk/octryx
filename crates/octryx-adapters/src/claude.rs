//! Adapter do Claude Code.
//!
//! Hooks, MCP e plugin ficam em `session_dir` (nada no worktree). O detector
//! usa os hooks como fonte primária e a tela só como fallback, nos padrões
//! vistos na Fase 0 (`2.1.329`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use octryx_core::api::{HookAction, HookDecision};
use octryx_core::{
    OscSequence, ScreenView, SessionState, StartupDialog, StartupDialogKind, StateChange,
    StateSource,
};
use regex::Regex;
use serde_json::{Value, json};
use tracing::debug;
use uuid::Uuid;

use crate::sandbox::{SandboxPath, claude_json_state_regex};

use crate::adapter::{Adapter, HookOutput, TrustEntry, VersionCheck};
use crate::claude_guard::{CLAUDE_READ_GUARD_EVENT, READ_GUARD_MATCHER, memory_project_slug};
use crate::commands::{COMMANDS, claude_command_markdown};
use crate::detect::{Deduping, StateDetector};
use crate::error::AdapterError;
use crate::hook::HookEvent;
use crate::plan::{FileLocation, PlannedFile, SpawnPlan};
use crate::spec::SessionSpec;

/// Versão do Claude Code exercitada na Fase 0.
pub const CLAUDE_TESTED_VERSION: &str = "2.1.353";

const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    "StopFailure",
    "SessionEnd",
];

/// Escrita, comando e toda ferramenta MCP. `Read`, `Grep` e afins ficam só com o guarda de leitura.
const PRETOOL_MATCHER: &str = "Bash|Edit|Write|MultiEdit|NotebookEdit|mcp__.*";

/// Prazo, em segundos, do guarda de leitura: roda local, sem daemon.
const READ_GUARD_TIMEOUT_SECS: u64 = 10;

/// Faz o Claude ler `@arquivo` com a tool Read. Sem isto a menção entra no contexto sem passar
/// por hook nenhum, inclusive em texto injetado na sessão.
const DISABLE_FILE_MENTIONS_ENV: &str = "CLAUDE_CODE_DISABLE_FILE_MENTIONS";

/// Padrões destrutivos de `[policy]` expressáveis na sintaxe `permissions.deny`.
///
/// Não há `Read(~/.claude/**)`: deny vence allow e bloquearia também a memória do projeto e os
/// `tool-results` da sessão. Os itens conhecidos são negados aqui (vale também para `cat` e afins
/// no Bash); o resto de `~/.claude` fica com o guarda de leitura (`claude_guard`).
const CLAUDE_DENY_RULES: &[&str] = &[
    "Bash(git push *)",
    "Bash(git reset --hard *)",
    "Bash(git clean *)",
    "Bash(git rebase *)",
    "Bash(git filter-branch *)",
    "Bash(git filter-repo *)",
    "Bash(sudo *)",
    "Read(~/.claude/.*)",
    "Read(~/.claude/*.json)",
    "Read(~/.claude/*.json.*)",
    "Read(~/.claude/*.jsonl)",
    "Read(~/.claude/*.md)",
    "Read(~/.claude/agents/**)",
    "Read(~/.claude/backups/**)",
    "Read(~/.claude/cache/**)",
    "Read(~/.claude/commands/**)",
    "Read(~/.claude/debug/**)",
    "Read(~/.claude/downloads/**)",
    "Read(~/.claude/file-history/**)",
    "Read(~/.claude/hooks/**)",
    "Read(~/.claude/ide/**)",
    "Read(~/.claude/image-cache/**)",
    "Read(~/.claude/paste-cache/**)",
    "Read(~/.claude/plans/**)",
    "Read(~/.claude/plugins/**)",
    "Read(~/.claude/rules/**)",
    "Read(~/.claude/session-env/**)",
    "Read(~/.claude/sessions/**)",
    "Read(~/.claude/shell-snapshots/**)",
    "Read(~/.claude/skills/**)",
    "Read(~/.claude/state/**)",
    "Read(~/.claude/statsig/**)",
    "Read(~/.claude/tasks/**)",
    "Read(~/.claude/teams/**)",
    "Read(~/.claude/telemetry/**)",
    "Read(~/.claude/todos/**)",
    "Read(~/.claude/projects/*/*.jsonl)",
    "Read(~/.claude/projects/*/*/subagents/**)",
    "Edit(~/.claude/**)",
    "Read(~/.codex/**)",
    "Edit(~/.codex/**)",
    "Read(~/.gemini/**)",
    "Edit(~/.gemini/**)",
    "Read(~/.cursor/**)",
    "Edit(~/.cursor/**)",
];

/// Adapter interativo do `claude`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeAdapter;

impl ClaudeAdapter {
    /// Cria o adapter. Não há estado: a versão alvo é a da Fase 0.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Adapter for ClaudeAdapter {
    fn accepts_input_while_busy(&self) -> bool {
        true
    }

    fn id(&self) -> &str {
        "claude-code"
    }

    fn credential_paths(&self) -> &'static [&'static str] {
        // `backups` guarda cópias do `.claude.json`.
        &[
            ".claude/.credentials.json",
            ".claude.json",
            ".claude/backups",
        ]
    }

    fn sandbox_state_dirs(&self, home: &std::path::Path) -> Vec<SandboxPath> {
        let mut state = vec![
            SandboxPath::Subpath(home.join(".claude")),
            SandboxPath::Subpath(home.join(".claude/backups")),
            SandboxPath::Subpath(home.join("Library/Caches/claude-cli-nodejs")),
        ];
        match claude_json_state_regex(home) {
            Ok(pattern) => state.push(SandboxPath::Regex(pattern)),
            Err(error) => {
                tracing::warn!(%error, "não foi possível canonicalizar HOME para o estado JSON do Claude")
            }
        }
        state
    }

    fn model_options(&self) -> Option<crate::ModelOptions> {
        Some(crate::ModelOptions::FLAGS)
    }

    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        let resuming = matches!(
            claude_conversation(&spec.extra_args),
            ClaudeConversation::Resumed(_)
        );
        let native = spec
            .native_session_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        debug!(
            session = %spec.session_id,
            native = %native,
            resuming,
            role = ?spec.role,
            "plano claude-code"
        );
        let bin = spec.octryx_bin.display().to_string();
        let session = spec.session_id.as_str();
        let hook_timeout =
            crate::spec::pre_exec_hook_timeout_secs(crate::spec::approval_timeout_seconds(spec));
        let settings = settings_json(
            session,
            &spec.octryx_bin,
            hook_timeout,
            crate::spec::cli_hook_deadline_secs(crate::spec::approval_timeout_seconds(spec)),
            memory_project_slug(&spec.workdir).as_deref(),
        )?;
        let mcp = mcp_json(session, &bin, spec.mcp_timeout_secs);
        let plugin = plugin_json(session);
        let mut files = vec![
            session_file("claude-settings.json", settings),
            session_file("mcp.json", mcp),
            session_file("plugin/.claude-plugin/plugin.json", plugin),
        ];
        for cmd in COMMANDS {
            files.push(session_file(
                &format!("plugin/commands/{}.md", cmd.slug),
                claude_command_markdown(session, cmd),
            ));
        }
        let mut args = vec![
            "--settings".to_string(),
            spec.session_dir
                .join("claude-settings.json")
                .display()
                .to_string(),
            "--mcp-config".to_string(),
            spec.session_dir.join("mcp.json").display().to_string(),
            "--strict-mcp-config".to_string(),
            "--plugin-dir".to_string(),
            spec.session_dir.join("plugin").display().to_string(),
        ];
        if !resuming {
            args.push("--session-id".to_string());
            args.push(native);
        }
        let own_prompt = spec.extra_args.iter().any(|arg| {
            arg == "--system-prompt"
                || arg == "--append-system-prompt"
                || arg.starts_with("--system-prompt=")
                || arg.starts_with("--append-system-prompt=")
        });
        if let Some(briefing) = crate::commands::role_briefing_for_spec(spec)
            && !own_prompt
        {
            args.push("--append-system-prompt".to_string());
            args.push(briefing);
        }
        debug!(session = %spec.session_id, token_env = %spec.token_env, "token de sessão será inserido pelo launcher");
        args.extend(spec.extra_args.iter().cloned());
        let mut env = crate::plan::token_and_shell_env(&spec.token_env);
        env.insert(DISABLE_FILE_MENTIONS_ENV.to_string(), "1".to_string());
        Ok(SpawnPlan {
            program: "claude".to_string(),
            args,
            env,
            files,
            git_exclude: Vec::new(),
            warnings: Vec::new(),
        })
    }

    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        debug!(session = %spec.session_id, "detector claude-code");
        Box::new(Deduping::new(ClaudeDetector::new()))
    }

    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare(CLAUDE_TESTED_VERSION, output)
    }

    fn hook_output(&self, event: &str, decision: Option<&HookDecision>) -> HookOutput {
        claude_hook_output(event, decision)
    }

    fn trust_entries(&self, spec: &SessionSpec) -> Vec<TrustEntry> {
        crate::trust::entries_for(crate::trust::home_join(".claude.json"), &spec.workdir)
    }

    fn trust_entry_exists(&self, entry: &TrustEntry) -> Result<bool, AdapterError> {
        crate::trust::claude_trust_exists(entry)
    }

    fn forget_trust(&self, entry: &TrustEntry) -> Result<(), AdapterError> {
        crate::trust::claude_forget_trust(entry)
    }

    fn oneshot_plan(
        &self,
        spec: &SessionSpec,
        prompt: &str,
        verdict_schema_json: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        let schema = crate::oneshot::schema_file(verdict_schema_json)?;
        // `--help` do 2.1.329: `--json-schema` é JSON inline, não caminho de arquivo.
        let mut args = vec![
            "-p".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
            "--permission-mode".to_string(),
            "plan".to_string(),
            "--tools".to_string(),
            "Read,Grep,Glob".to_string(),
            "--json-schema".to_string(),
            verdict_schema_json.trim().to_string(),
        ];
        args.extend(spec.extra_args.iter().cloned());
        args.push("--".to_string());
        args.push(prompt.to_string());
        Ok(SpawnPlan {
            program: "claude".to_string(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files: vec![schema],
            git_exclude: Vec::new(),
            warnings: vec![
                "revisor oneshot: --permission-mode plan e tools Read,Grep,Glob (só leitura)"
                    .to_string(),
            ],
        })
    }

    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        crate::oneshot::parse_claude(stdout)
    }

    fn resume_args(&self, native_session_id: &str) -> Option<Vec<String>> {
        if native_session_id.is_empty() {
            return None;
        }
        Some(vec!["--resume".to_string(), native_session_id.to_string()])
    }
}

/// Conversa que os argumentos do Claude pedem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeConversation {
    /// Conversa nova (ou cópia com `--fork-session`): o Octryx escolhe o id com `--session-id`.
    New,
    /// `--resume`/`--continue`: o Claude recusa `--session-id`. Traz o id quando é conhecido
    /// (`--continue` e `--resume` sem valor deixam a escolha para o Claude).
    Resumed(Option<String>),
}

/// Lê `--resume`/`-r` e `--continue`/`-c` nos argumentos passados ao Claude, até um `--`.
#[must_use]
pub fn claude_conversation(args: &[String]) -> ClaudeConversation {
    let options: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
        .collect();
    if options.contains(&"--fork-session") {
        return ClaudeConversation::New;
    }
    let mut continued = false;
    for (index, arg) in options.iter().enumerate() {
        let inline = arg
            .strip_prefix("--resume=")
            .or_else(|| arg.strip_prefix("-r").filter(|value| !value.is_empty()));
        if let Some(id) = inline {
            return ClaudeConversation::Resumed(session_uuid(id));
        }
        if matches!(*arg, "--resume" | "-r") {
            return ClaudeConversation::Resumed(
                options.get(index + 1).and_then(|v| session_uuid(v)),
            );
        }
        continued |= matches!(*arg, "--continue" | "-c");
    }
    if continued {
        ClaudeConversation::Resumed(None)
    } else {
        ClaudeConversation::New
    }
}

/// `--resume` também aceita um termo de busca; só um UUID é id de conversa.
fn session_uuid(value: &str) -> Option<String> {
    Uuid::parse_str(value).ok().map(|_| value.to_string())
}

fn session_file(path: &str, contents: String) -> PlannedFile {
    PlannedFile {
        location: FileLocation::SessionDir,
        path: PathBuf::from(path),
        contents,
        marker: true,
    }
}

fn settings_json(
    session_id: &str,
    bin: &Path,
    pre_exec_timeout_secs: u64,
    cli_deadline_secs: u64,
    memory_project: Option<&str>,
) -> Result<String, AdapterError> {
    let mut hooks = serde_json::Map::new();
    for event in HOOK_EVENTS {
        let command = format!(
            "{} hook claude-code {event}",
            shell_quote(&bin.display().to_string())
        );
        let command = if *event == "PreToolUse" {
            format!(
                "{} hook --deadline-secs {} claude-code {event}",
                shell_quote(&bin.display().to_string()),
                cli_deadline_secs
            )
        } else {
            command
        };
        let mut group = serde_json::Map::new();
        if *event == "PermissionRequest" {
            group.insert("matcher".to_string(), Value::String("*".into()));
        } else if *event == "PreToolUse" {
            group.insert("matcher".to_string(), Value::String(PRETOOL_MATCHER.into()));
        }
        let mut hook_cmd = serde_json::Map::new();
        hook_cmd.insert("type".to_string(), json!("command"));
        hook_cmd.insert("command".to_string(), json!(command));
        if *event == "PreToolUse" {
            hook_cmd.insert("timeout".to_string(), json!(pre_exec_timeout_secs));
            hook_cmd.insert("onFailure".to_string(), json!("block"));
        }
        group.insert("hooks".to_string(), json!([Value::Object(hook_cmd)]));
        let mut groups = vec![Value::Object(group)];
        if *event == "PreToolUse" {
            // O slug só tem letras, dígitos e `-`: não precisa de aspas.
            let guard = format!(
                "{} hook claude-code {CLAUDE_READ_GUARD_EVENT} {}",
                shell_quote(&bin.display().to_string()),
                memory_project.unwrap_or_default()
            );
            groups.push(json!({
                "matcher": READ_GUARD_MATCHER,
                "hooks": [{
                    "type": "command",
                    "command": guard.trim_end(),
                    "timeout": READ_GUARD_TIMEOUT_SECS,
                    "onFailure": "block",
                }],
            }));
        }
        hooks.insert((*event).to_string(), Value::Array(groups));
    }
    let mut root = serde_json::Map::new();
    root.insert("_octryx".to_string(), Value::String(session_id.to_string()));
    root.insert("hooks".to_string(), Value::Object(hooks));
    root.insert(
        "permissions".to_string(),
        json!({ "deny": CLAUDE_DENY_RULES }),
    );
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|err| {
            AdapterError::InvalidAdapter {
                reason: err.to_string(),
            }
        })?
    ))
}

fn mcp_json(session_id: &str, bin: &str, timeout_secs: u32) -> String {
    let timeout_ms = u64::from(timeout_secs) * 1000;
    let value = json!({
        "_octryx": session_id,
        "mcpServers": {
            "octryx": {
                "command": bin,
                "args": ["mcp"],
                "timeout": timeout_ms,
            }
        }
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("mcp json")
    )
}

fn plugin_json(session_id: &str) -> String {
    let value = json!({
        "_octryx": session_id,
        "name": "octryx",
        "version": "0.1.0",
        "description": "Comandos Octryx: /dispatch, /ask, /status, /pause, /end"
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("plugin json")
    )
}

/// Aspas simples para o shell do Claude Code, com `'` interno virando `'"'"'`.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'"'"'"#))
}

/// Claude Code: exit 2 + motivo no stderr bloqueia a tool (D26). `ask` nesta fase
/// também bloqueia, com o motivo devolvido pelo daemon.
fn claude_hook_output(event: &str, decision: Option<&HookDecision>) -> HookOutput {
    if event != "PreToolUse" {
        return HookOutput::default();
    }
    match decision.map(|item| item.action) {
        None | Some(HookAction::Allow) => HookOutput::default(),
        Some(HookAction::Deny | HookAction::Ask) => {
            let reason = decision
                .map(|item| item.reason.as_str())
                .filter(|reason| !reason.is_empty())
                .unwrap_or("bloqueado pela política");
            HookOutput {
                stdout: String::new(),
                stderr: reason.to_string(),
                exit_code: 2,
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotificationKind {
    Permission,
    Idle,
    Unknown,
}

/// `idle_prompt` foi gravado no Claude Code 2.1.329: depois de um `Stop`, ~60 s
/// sem input, o payload traz `notification_type: idle_prompt` e
/// `message: "Claude is waiting for your input"`. `permission_prompt` é o aviso
/// de permissão correspondente; o diálogo em si chega por `PermissionRequest`.
fn notification_kind(payload: &Value) -> NotificationKind {
    let notification_type = payload
        .get("notification_type")
        .and_then(Value::as_str)
        .unwrap_or("");
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if notification_type == "idle_prompt" || message.contains("waiting for your input") {
        return NotificationKind::Idle;
    }
    if notification_type == "permission_prompt" || message.contains("permission") {
        return NotificationKind::Permission;
    }
    NotificationKind::Unknown
}

struct ClaudeDetector {
    permission: Regex,
    idle_chrome: Regex,
    folder_trust: Regex,
    state: Option<SessionState>,
}

impl ClaudeDetector {
    fn new() -> Self {
        Self {
            permission: Regex::new(r"Do you want to proceed\?|Esc to cancel")
                .expect("regex de permissão"),
            idle_chrome: Regex::new(r"for shortcuts|mode on").expect("regex de prompt"),
            folder_trust: Regex::new(r"Quick safety check|Trust this (?:repository|folder)\?")
                .expect("regex de confiança"),
            state: None,
        }
    }

    fn exited(&self) -> bool {
        matches!(self.state, Some(SessionState::Exited { .. }))
    }

    /// `startup`, `resume` e `clear` voltam a `Idle`. `compact` (pode ocorrer
    /// no meio de um turno) e qualquer outro `source` não mudam o estado.
    fn on_session_start(&mut self, event: &HookEvent) -> Option<StateChange> {
        let source = event
            .payload
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("");
        match source {
            "startup" | "resume" | "clear" => self.emit(
                SessionState::Idle,
                StateSource::Hook,
                format!("hook SessionStart source={source}"),
            ),
            "compact" => {
                debug!(source, "SessionStart compact não altera o estado");
                None
            }
            other => {
                debug!(source = other, "SessionStart com source desconhecido");
                None
            }
        }
    }

    /// Permissão pede atenção. Ociosidade (`Claude is waiting for your input`)
    /// e tipo desconhecido não mudam o estado: em `Idle` o Core precisa continuar
    /// podendo injetar. O payload desconhecido fica no log.
    fn on_notification(&mut self, event: &HookEvent) -> Option<StateChange> {
        let kind = notification_kind(&event.payload);
        match kind {
            NotificationKind::Permission => self.emit(
                SessionState::NeedsAttention,
                StateSource::Hook,
                "hook Notification permissão".to_string(),
            ),
            NotificationKind::Idle => {
                debug!("Notification de ociosidade não altera o estado");
                None
            }
            NotificationKind::Unknown => {
                tracing::info!(
                    payload = %event.payload,
                    "Notification de tipo desconhecido; sem mudança de estado"
                );
                None
            }
        }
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

impl StateDetector for ClaudeDetector {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }

    fn on_osc(&mut self, _osc: &OscSequence) -> Option<StateChange> {
        None
    }

    fn on_screen(&mut self, screen: &dyn ScreenView) -> Option<StateChange> {
        if self.exited() {
            return None;
        }
        let text = screen.text();
        if self.permission.is_match(&text) {
            return self.emit(
                SessionState::NeedsAttention,
                StateSource::Screen,
                "tela Do you want to proceed? / Esc to cancel".to_string(),
            );
        }
        let idle_ok = matches!(
            self.state,
            None | Some(SessionState::NeedsAttention) | Some(SessionState::Starting)
        );
        if idle_ok && self.idle_chrome.is_match(&text) {
            return self.emit(
                SessionState::Idle,
                StateSource::Screen,
                "tela com prompt livre".to_string(),
            );
        }
        None
    }

    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange> {
        if event.harness != "claude-code" {
            return None;
        }
        if self.exited() {
            return None;
        }
        match event.name.as_str() {
            "SessionStart" => self.on_session_start(event),
            "UserPromptSubmit" => self.emit(
                SessionState::Busy,
                StateSource::Hook,
                "hook UserPromptSubmit".to_string(),
            ),
            "PermissionRequest" => self.emit(
                SessionState::NeedsAttention,
                StateSource::Hook,
                "hook PermissionRequest".to_string(),
            ),
            "Notification" => self.on_notification(event),
            "Stop" => self.emit(
                SessionState::Idle,
                StateSource::Hook,
                "hook Stop".to_string(),
            ),
            "StopFailure" => {
                let error = event
                    .payload
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown");
                self.emit(
                    SessionState::Idle,
                    StateSource::Hook,
                    format!("hook StopFailure error={error}"),
                )
            }
            // `/resume` e `/clear` disparam `SessionEnd` da conversa antiga com o processo
            // vivo (seguido de `SessionStart`). Quem encerra a sessão é a saída do processo.
            "SessionEnd" => {
                let reason = event
                    .payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                debug!(
                    reason,
                    "SessionEnd não altera o estado; vale a saída do processo"
                );
                None
            }
            _ => None,
        }
    }

    fn on_silence(&mut self, _elapsed: Duration) -> Option<StateChange> {
        None
    }

    fn on_exit(&mut self, code: Option<i32>) -> Option<StateChange> {
        let detail = match code {
            Some(code) => format!("exit {code}"),
            None => "exit".to_string(),
        };
        self.emit(SessionState::Exited { code }, StateSource::Process, detail)
    }

    fn on_startup_screen(&mut self, screen: &dyn ScreenView) -> Option<StartupDialog> {
        let text = screen.text();
        if self.folder_trust.is_match(&text) {
            // Nas duas versões da tela (a do 2.1.354 pergunta "Trust this repository?") a opção
            // padrão é "No, exit"; Down seleciona "Yes, I trust this ...".
            return Some(StartupDialog {
                kind: StartupDialogKind::FolderTrust,
                response: b"\x1b[B\r".to_vec(),
                detail: "tela Quick safety check ou Trust this repository?".to_string(),
            });
        }
        None
    }
}

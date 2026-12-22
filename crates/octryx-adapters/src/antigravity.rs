//! Adapter do Antigravity CLI (`agy`).
//!
//! Hooks, plugin MCP e skills (`/dispatch`, `/ask`, `/status`, `/pause`, `/end`) ficam em `.agents/` no worktree, com marcador e
//! exclude (F6, D17). `agy --settings` não aceita hooks, mas aceita
//! `trustedWorkspaces` só para a sessão (não grava na config global). Se
//! `.agents/hooks.json` já existe sem o marcador, o plano não o substitui e o
//! detector passa a ler Busy/Idle na tela.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use octryx_core::api::{HookAction, HookDecision, tools_for_role};
use octryx_core::{
    OscSequence, ScreenView, SessionRole, SessionState, StartupDialog, StartupDialogKind,
    StateChange, StateSource,
};
use regex::Regex;
use serde_json::{Value, json};
use tracing::debug;

use crate::adapter::{Adapter, HookOutput, TrustEntry, VersionCheck};
use crate::commands::{COMMANDS, skill_markdown};
use crate::detect::{Deduping, StateDetector};
use crate::error::AdapterError;
use crate::hook::HookEvent;
use crate::marker::contents_have_marker;
use crate::plan::{FileLocation, PlannedFile, SpawnPlan};
use crate::spec::SessionSpec;

/// Versão do Antigravity CLI exercitada na Fase 0.
pub const AGY_TESTED_VERSION: &str = "1.6.1";

const HOOKS_PATH: &str = ".agents/hooks.json";
const PLUGIN_JSON: &str = ".agents/plugins/octryx/plugin.json";
const MCP_JSON: &str = ".agents/plugins/octryx/mcp_config.json";
fn skill_path(slug: &str) -> String {
    format!(".agents/plugins/octryx/skills/{slug}/SKILL.md")
}

const HOOK_EVENTS: &[&str] = &["SessionStart", "PreInvocation", "PreToolUse", "Stop"];

/// Padrões destrutivos expressáveis em `permissions.deny` do `--settings` do agy, que casa por
/// prefixo do comando. Regras no formato `Bash(...)` são ignoradas por ele (medido no 1.6.1).
const AGY_DENY_RULES: &[&str] = &[
    "command(git push)",
    "command(git reset --hard)",
    "command(git clean)",
    "command(git rebase)",
    "command(sudo)",
];

/// O agy 1.6.1 ignora `enableTerminalSandbox: false`: sem `BypassSandbox`, todo comando falha
/// dentro do sandbox do Octryx.
const AGY_SANDBOX_NOTE: &str = "\n\nNesta sessão, use `BypassSandbox: true` em todo `run_command`; isso desliga só o sandbox interno do agy, que não funciona aqui. O sandbox do Octryx continua valendo. Não altere `~/.gemini`.\n";

/// O `agy -p` nega comandos de terminal e, quando o modelo tenta um, sai com resposta vazia.
const AGY_REVIEW_NOTE: &str = "\n\nVocê está em modo só leitura e sem terminal: não execute \
comandos (nem git). Use apenas o diff acima e as ferramentas de leitura de arquivos.";

/// Adapter interativo do `agy`.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityAdapter;

impl AntigravityAdapter {
    /// Cria o adapter. Não há estado: a versão alvo é a da Fase 0.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// O usuário já escolheu o modo de execução do agy.
fn chooses_mode(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let name = arg.split('=').next().unwrap_or_default();
        matches!(
            name.trim_start_matches('-'),
            "mode" | "dangerously-skip-permissions"
        ) && name.starts_with('-')
    })
}

/// `--server` em qualquer forma aceita pelo agy (`-server`, `--server=true`, `--no-server`).
fn is_server_flag(arg: &str) -> bool {
    let name = arg.split('=').next().unwrap_or_default();
    matches!(name, "--server" | "-server" | "--no-server" | "-no-server")
}

impl Adapter for AntigravityAdapter {
    /// Conferido no agy 1.6.0 (EXEC-011, L1): texto colado durante o turno é processado sem se perder.
    fn accepts_input_while_busy(&self) -> bool {
        true
    }

    fn id(&self) -> &str {
        "antigravity"
    }

    fn credential_paths(&self) -> &'static [&'static str] {
        &[
            ".gemini/oauth_creds.json",
            ".gemini/antigravity-cli/antigravity-oauth-token",
        ]
    }

    fn adapt_plan_for_os_sandbox(&self, plan: &mut SpawnPlan) {
        // Ligado a um servidor compartilhado, o agy executaria os comandos no processo do
        // servidor, fora deste sandbox. `--no-server` existe desde o 1.6.0.
        let before = plan.args.len();
        plan.args.retain(|arg| !is_server_flag(arg));
        if plan.args.len() != before {
            plan.warnings.push(
                "agy: --server ignorado; com o sandbox ativo a sessão roda sem servidor compartilhado"
                    .to_string(),
            );
        }
        plan.args.insert(0, "--no-server".to_string());
        // O agy roda cada `run_command` no próprio seatbelt (grava perfis em
        // `~/.gemini/sandbox/profiles`), que não aninha no perfil do Octryx. Desliga o dele
        // pelo `--settings` da sessão; o perfil de fora garante os limites.
        let Some(pos) = plan.args.iter().position(|arg| arg == "--settings") else {
            return;
        };
        let Some(raw) = plan.args.get(pos + 1) else {
            return;
        };
        let Ok(Value::Object(mut settings)) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        settings.insert("enableTerminalSandbox".to_string(), Value::Bool(false));
        plan.args[pos + 1] = Value::Object(settings).to_string();
        if let Some(role) = plan
            .files
            .iter_mut()
            .find(|file| file.path.ends_with("skills/role/SKILL.md"))
        {
            role.contents.push_str(AGY_SANDBOX_NOTE);
        }
    }

    fn sandbox_state_dirs(&self, home: &std::path::Path) -> Vec<crate::sandbox::SandboxPath> {
        [".gemini/antigravity-cli", ".gemini/antigravity"]
            .into_iter()
            .map(|path| crate::sandbox::SandboxPath::Subpath(home.join(path)))
            .collect()
    }

    fn model_options(&self) -> Option<crate::ModelOptions> {
        Some(crate::ModelOptions::FLAGS)
    }

    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        debug!(
            session = %spec.session_id,
            role = ?spec.role,
            "plano antigravity"
        );
        let session = spec.session_id.as_str();
        let bin = spec.octryx_bin.display().to_string();
        let user_hooks = user_owns_hooks(&spec.workdir, session);
        let mut files = Vec::new();
        let mut git_exclude = Vec::new();
        debug!(session = %spec.session_id, token_env = %spec.token_env, "token de sessão será inserido pelo launcher; agy repassa o ambiente ao MCP e aos hooks");
        let mut warnings = Vec::new();
        if user_hooks {
            warnings.push(
                ".agents/hooks.json já existe sem o marcador desta sessão; o arquivo foi preservado e o detector usa a tela para Busy e Idle"
                    .to_string(),
            );
        } else {
            let hook_timeout = crate::spec::pre_exec_hook_timeout_secs(
                crate::spec::approval_timeout_seconds(spec),
            );
            files.push(workdir_file(
                HOOKS_PATH,
                hooks_json(
                    session,
                    &bin,
                    hook_timeout,
                    crate::spec::cli_hook_deadline_secs(crate::spec::approval_timeout_seconds(
                        spec,
                    )),
                )?,
            ));
            git_exclude.push(HOOKS_PATH.to_string());
        }
        files.push(workdir_file(PLUGIN_JSON, plugin_json(session)));
        files.push(workdir_file(
            MCP_JSON,
            mcp_json(session, &bin, spec.mcp_timeout_secs),
        ));
        for cmd in COMMANDS {
            let mut skill = skill_markdown(session, cmd.slug, cmd);
            skill.push_str("\nNo agy, as tools do Octryx ficam no servidor MCP `octryx_octryx` (por exemplo `call_mcp_tool` com `ServerName: \"octryx_octryx\"` e `ToolName: \"status\"`).\n");
            files.push(workdir_file(&skill_path(cmd.slug), skill));
        }
        if let Some(briefing) = crate::commands::role_briefing_for_spec(spec) {
            files.push(workdir_file(
                &skill_path("role"),
                format!(
                    "---\nname: role\ndescription: Papel desta sessão no Octryx e como trabalhar com as tools do Octryx. Leia no início da sessão e sempre que for delegar, esperar ou entregar.\n---\n\n{}\n\n{briefing}\n\nNo agy, as tools do Octryx ficam no servidor MCP `octryx_octryx`.\n",
                    crate::marker::comment_marker_line(session)
                ),
            ));
        }
        git_exclude.push(".agents/plugins/octryx/".to_string());

        let mut args = Vec::new();
        let mut settings = serde_json::Map::new();
        if spec.managed_worktree {
            settings.insert(
                "trustedWorkspaces".to_string(),
                json!(trusted_workspace_paths(&spec.workdir)),
            );
        }
        settings.insert(
            "permissions".to_string(),
            json!({
                "deny": AGY_DENY_RULES,
                "allow": octryx_mcp_allow_rules(),
            }),
        );
        args.push("--settings".to_string());
        args.push(Value::Object(settings).to_string());
        // O modo Auto liga o sandbox do próprio agy mesmo com `enableTerminalSandbox: false`
        // (medido no 1.6.2). Ele não aninha no do Octryx, e todo comando do lead falharia.
        if spec.lead_sandbox_active && !chooses_mode(&spec.extra_args) {
            args.extend(["--mode".to_string(), "accept-edits".to_string()]);
        }
        args.extend(spec.extra_args.iter().cloned());
        Ok(SpawnPlan {
            program: "agy".to_string(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files,
            git_exclude,
            warnings,
        })
    }

    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        let screen_mode = user_owns_hooks(&spec.workdir, spec.session_id.as_str());
        debug!(session = %spec.session_id, screen_mode, "detector antigravity");
        Box::new(Deduping::new(AgyDetector::new(screen_mode)))
    }

    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare(AGY_TESTED_VERSION, output)
    }

    fn hook_output(&self, event: &str, decision: Option<&HookDecision>) -> HookOutput {
        agy_hook_output(event, decision)
    }

    fn hook_allow_carries_reason(&self) -> bool {
        true
    }

    fn trust_entries(&self, spec: &SessionSpec) -> Vec<TrustEntry> {
        crate::trust::entries_for(
            crate::trust::home_join(".gemini/antigravity-cli/settings.json"),
            &spec.workdir,
        )
    }

    fn trust_entry_exists(&self, entry: &TrustEntry) -> Result<bool, AdapterError> {
        crate::trust::agy_trust_exists(entry)
    }

    fn forget_trust(&self, entry: &TrustEntry) -> Result<(), AdapterError> {
        crate::trust::agy_forget_trust(entry)
    }

    fn oneshot_plan(
        &self,
        spec: &SessionSpec,
        prompt: &str,
        verdict_schema_json: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        let schema = crate::oneshot::schema_file(verdict_schema_json)?;
        let mut args = vec![
            "-p".to_string(),
            format!("{prompt}{AGY_REVIEW_NOTE}"),
            "--output-format".to_string(),
            "json".to_string(),
            "--mode".to_string(),
            "plan".to_string(),
            "--json-schema".to_string(),
            crate::oneshot::schema_path(spec),
        ];
        args.extend(
            spec.extra_args
                .iter()
                .filter(|arg| !is_server_flag(arg))
                .cloned(),
        );
        // O revisor também não pode sair do sandbox pelo servidor compartilhado.
        args.push("--no-server".to_string());
        Ok(SpawnPlan {
            program: "agy".to_string(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files: vec![schema],
            git_exclude: Vec::new(),
            warnings: vec!["revisor oneshot: agy --mode plan (só leitura)".to_string()],
        })
    }

    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        crate::oneshot::parse_agy(stdout)
    }

    fn resume_args(&self, native_session_id: &str) -> Option<Vec<String>> {
        if native_session_id.is_empty() {
            return None;
        }
        Some(vec![
            "--conversation".to_string(),
            native_session_id.to_string(),
        ])
    }
}

/// Tools do servidor MCP `octryx` (plugin `octryx`) liberadas por sessão, sem diálogo.
fn octryx_mcp_allow_rules() -> Vec<String> {
    let mut rules = vec![
        "mcp(octryx*)".to_string(),
        "mcp(octryx_octryx/*)".to_string(),
    ];
    let mut names = std::collections::BTreeSet::new();
    for role in [SessionRole::Lead, SessionRole::Worker] {
        names.extend(tools_for_role(role).iter().copied());
    }
    for tool in names {
        rules.push(format!("mcp(octryx_octryx/{tool})"));
    }
    rules
}

/// Formas lógica e resolvida do `workdir` (ex.: `/tmp/x` e `/private/tmp/x` no macOS).
fn trusted_workspace_paths(workdir: &Path) -> Vec<String> {
    let logical = workdir.display().to_string();
    let mut paths = vec![logical.clone()];
    if let Ok(resolved) = fs::canonicalize(workdir) {
        let resolved = resolved.display().to_string();
        if resolved != logical {
            paths.push(resolved);
        }
    }
    paths
}

fn workdir_file(path: &str, contents: String) -> PlannedFile {
    PlannedFile {
        location: FileLocation::Workdir,
        path: PathBuf::from(path),
        contents,
        marker: true,
    }
}

fn user_owns_hooks(workdir: &Path, session_id: &str) -> bool {
    let path = workdir.join(HOOKS_PATH);
    match fs::read_to_string(&path) {
        Ok(text) => !contents_have_marker(&text, session_id),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

fn hooks_json(
    session_id: &str,
    bin: &str,
    pre_exec_timeout_secs: u64,
    cli_deadline_secs: u64,
) -> Result<String, AdapterError> {
    let mut group = serde_json::Map::new();
    // O marcador fica dentro do grupo: a chave de topo do hooks.json é o nome
    // do hook. Um "_octryx" solto faz o agy ignorar o arquivo.
    group.insert("_octryx".to_string(), Value::String(session_id.to_string()));
    for event in HOOK_EVENTS {
        let command = if *event == "PreToolUse" {
            format!(
                "{} hook --deadline-secs {} antigravity {event}",
                shell_quote(bin),
                cli_deadline_secs
            )
        } else {
            format!("{} hook antigravity {event}", shell_quote(bin))
        };
        let mut hook_cmd = serde_json::Map::new();
        hook_cmd.insert("type".to_string(), json!("command"));
        hook_cmd.insert("command".to_string(), json!(command));
        if matches!(*event, "PreToolUse" | "PreInvocation") {
            hook_cmd.insert("timeout".to_string(), json!(pre_exec_timeout_secs));
        }
        // O agy só dispara `PreToolUse` com o comando dentro de `hooks`; na forma direta, usada
        // pelos outros eventos, ele ignora o hook sem avisar (medido no 1.6.1).
        let entry = if *event == "PreToolUse" {
            json!({ "matcher": "*", "hooks": [Value::Object(hook_cmd)] })
        } else {
            Value::Object(hook_cmd)
        };
        group.insert((*event).to_string(), json!([entry]));
    }
    let mut root = serde_json::Map::new();
    root.insert("octryx".to_string(), Value::Object(group));
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|err| {
            AdapterError::InvalidAdapter {
                reason: err.to_string(),
            }
        })?
    ))
}

fn plugin_json(session_id: &str) -> String {
    let value = json!({
        "_octryx": session_id,
        "name": "octryx"
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("plugin json")
    )
}

fn mcp_json(session_id: &str, bin: &str, timeout_secs: u32) -> String {
    let value = json!({
        "_octryx": session_id,
        "mcpServers": {
            "octryx": {
                "command": bin,
                "args": ["mcp"],
                "timeout": u64::from(timeout_secs) * 1000
            }
        }
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&value).expect("mcp json")
    )
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'"'"'"#))
}

/// `agy` PreToolUse lê JSON em stdout (`{"decision":"allow"|"deny"|"ask"}`).
fn agy_hook_output(event: &str, decision: Option<&HookDecision>) -> HookOutput {
    if event != "PreToolUse" {
        return HookOutput::default();
    }
    let action = decision
        .map(|item| item.action)
        .unwrap_or(HookAction::Allow);
    let name = match action {
        HookAction::Allow => "allow",
        HookAction::Deny => "deny",
        HookAction::Ask => "ask",
    };
    let mut body = json!({ "decision": name });
    if let Some(item) = decision
        && !item.reason.is_empty()
    {
        body["reason"] = json!(item.reason);
    }
    HookOutput {
        stdout: format!("{body}\n"),
        stderr: String::new(),
        exit_code: 0,
    }
}

struct AgyDetector {
    permission: Regex,
    harness_permission: Regex,
    permission_options: Regex,
    idle_chrome: Regex,
    folder_trust: Regex,
    announcement: Regex,
    screen_mode: bool,
    state: Option<SessionState>,
    permission_was_busy: bool,
}

impl AgyDetector {
    fn new(screen_mode: bool) -> Self {
        Self {
            permission: Regex::new(r"Requesting permission for:|Run this command\?")
                .expect("regex de permissão"),
            harness_permission: Regex::new(
                r"Allow access to this file\?|Allow access to this URL\?|Allow calling this tool\?",
            )
            .expect("regex de permissão do harness"),
            permission_options: Regex::new(r"Yes, allow|Yes, and always|No, deny")
                .expect("regex de resposta de permissão"),
            idle_chrome: Regex::new(r"for shortcuts").expect("regex de prompt"),
            folder_trust: Regex::new(r"Do you trust the contents of this project\?")
                .expect("regex de confiança"),
            announcement: Regex::new(r"(?i)esc to dismiss").expect("regex de anúncio"),
            screen_mode,
            state: None,
            permission_was_busy: false,
        }
    }

    fn exited(&self) -> bool {
        matches!(self.state, Some(SessionState::Exited { .. }))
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

impl StateDetector for AgyDetector {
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
        if self.permission.is_match(&text)
            || (self.harness_permission.is_match(&text) && self.permission_options.is_match(&text))
        {
            // A tela é relida enquanto o pedido está aberto: só a primeira leitura vê o estado anterior.
            if self.state != Some(SessionState::NeedsAttention) {
                self.permission_was_busy = self.state == Some(SessionState::Busy);
            }
            return self.emit(
                SessionState::NeedsAttention,
                StateSource::Screen,
                "tela Requesting permission for / Run this command?".to_string(),
            );
        }
        let idle_ok = self.screen_mode
            || matches!(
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
        if self.state == Some(SessionState::NeedsAttention) && self.permission_was_busy {
            return self.emit(
                SessionState::Busy,
                StateSource::Screen,
                "pedido de permissão respondido".to_string(),
            );
        }
        if !self.screen_mode {
            return None;
        }
        if text.chars().any(|ch| !ch.is_whitespace()) {
            return self.emit(
                SessionState::Busy,
                StateSource::Screen,
                "tela sem prompt livre".to_string(),
            );
        }
        None
    }

    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange> {
        if self.exited() || event.harness != "antigravity" {
            return None;
        }
        match event.name.as_str() {
            "SessionStart" => self.emit(
                SessionState::Idle,
                StateSource::Hook,
                "hook SessionStart".to_string(),
            ),
            "PreInvocation" => self.emit(
                SessionState::Busy,
                StateSource::Hook,
                "hook PreInvocation".to_string(),
            ),
            "Stop" => self.emit(
                SessionState::Idle,
                StateSource::Hook,
                "hook Stop".to_string(),
            ),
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
            return Some(StartupDialog {
                kind: StartupDialogKind::FolderTrust,
                response: b"\r".to_vec(),
                detail: "tela Do you trust the contents of this project?".to_string(),
            });
        }
        if self.announcement.is_match(&text) {
            return Some(StartupDialog {
                kind: StartupDialogKind::Announcement,
                response: b"\x1b".to_vec(),
                detail: "tela esc to dismiss".to_string(),
            });
        }
        None
    }
}

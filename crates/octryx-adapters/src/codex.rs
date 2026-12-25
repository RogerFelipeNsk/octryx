//! Adapter do Codex CLI.
//!
//! MCP e `notify` vão em overrides `-c` (argv, sem shell). Skills `/dispatch`,
//! `/ask`, `/status`, `/pause` e `/end` ficam em `.agents/skills/` no worktree, com marcador e
//! exclude (F6). Não há `CODEX_HOME` temporário. O detector usa `OSC 7501`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use octryx_core::api::{HookAction, HookDecision};
use octryx_core::{
    OscSequence, ScreenView, SessionRole, SessionState, StartupDialog, StartupDialogKind,
    StateChange, StateSource,
};
use regex::Regex;
use tracing::{debug, warn};

use crate::adapter::{Adapter, HookOutput, TrustEntry, VersionCheck};
use crate::commands::{COMMANDS, skill_markdown};
use crate::detect::{Deduping, ScreenSignal, StateDetector};
use crate::error::AdapterError;
use crate::hook::HookEvent;
use crate::plan::{FileLocation, PlannedFile, SpawnPlan};
use crate::spec::SessionSpec;

/// Versão do Codex CLI exercitada na Fase 0.
pub const CODEX_TESTED_VERSION: &str = "0.179.0";

/// Nome da variável do `data_dir` do daemon, que o Codex não herda no MCP sem `env_vars`.
const DATA_DIR_ENV: &str = "OCTRYX_DATA_DIR";

fn skill_path(slug: &str) -> String {
    format!(".agents/skills/octryx-{slug}/SKILL.md")
}

/// Adapter interativo do `codex`.
#[derive(Debug, Default, Clone, Copy)]
pub struct CodexAdapter;

impl CodexAdapter {
    /// Cria o adapter. Não há estado: a versão alvo é a da Fase 0.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Adapter for CodexAdapter {
    fn accepts_input_while_busy(&self) -> bool {
        true
    }

    fn id(&self) -> &str {
        "codex"
    }

    fn credential_paths(&self) -> &'static [&'static str] {
        &[".codex/auth.json"]
    }

    fn adapt_plan_for_os_sandbox(&self, plan: &mut SpawnPlan) {
        // `-s workspace-write` faz o Codex rodar cada comando no próprio seatbelt, que falha
        // aninhado no perfil do Octryx ("command failed; retry without sandbox?"). Dentro do
        // sandbox de SO o Codex roda sem o dele; as raízes extras do workspace-write saem junto.
        let explicit_approval = plan.args.iter().enumerate().any(|(i, arg)| {
            arg == "-a"
                || arg == "--ask-for-approval"
                || arg.starts_with("--ask-for-approval=")
                || arg == "--yolo"
                || arg == "--dangerously-bypass-approvals-and-sandbox"
                || (arg == "-c"
                    && plan
                        .args
                        .get(i + 1)
                        .is_some_and(|v| v.starts_with("approval_policy=")))
                || arg.starts_with("-capproval_policy=")
        });
        let mut has_bypass_or_full = false;
        let mut args = Vec::with_capacity(plan.args.len() + 4);
        let mut iter = std::mem::take(&mut plan.args).into_iter().peekable();
        while let Some(arg) = iter.next() {
            if matches!(arg.as_str(), "-s" | "--sandbox")
                && iter.peek().is_some_and(|value| value == "workspace-write")
            {
                iter.next();
                args.push("-s".to_string());
                args.push("danger-full-access".to_string());
                has_bypass_or_full = true;
            } else if matches!(
                arg.as_str(),
                "-s=workspace-write" | "-sworkspace-write" | "--sandbox=workspace-write"
            ) {
                args.push("-s".to_string());
                args.push("danger-full-access".to_string());
                has_bypass_or_full = true;
            } else if matches!(
                arg.as_str(),
                "--yolo"
                    | "--dangerously-bypass-approvals-and-sandbox"
                    | "-s=danger-full-access"
                    | "-sdanger-full-access"
                    | "--sandbox=danger-full-access"
            ) || (matches!(arg.as_str(), "-s" | "--sandbox")
                && iter
                    .peek()
                    .is_some_and(|value| value == "danger-full-access"))
            {
                has_bypass_or_full = true;
                args.push(arg);
            } else if matches!(arg.as_str(), "-c" | "--config")
                && iter
                    .peek()
                    .is_some_and(|value| value.starts_with("sandbox_workspace_write."))
            {
                iter.next();
            } else {
                let is_full_override = (matches!(arg.as_str(), "-c" | "--config")
                    && iter
                        .peek()
                        .and_then(|v| parse_sandbox_mode_override(v))
                        .is_some_and(|v| v == "danger-full-access"))
                    || arg
                        .strip_prefix("--config=")
                        .or_else(|| {
                            (!arg.starts_with("--"))
                                .then(|| arg.strip_prefix("-c"))
                                .flatten()
                        })
                        .and_then(parse_sandbox_mode_override)
                        .is_some_and(|v| v == "danger-full-access");
                if is_full_override {
                    has_bypass_or_full = true;
                }
                args.push(arg);
            }
        }
        plan.args = args;
        // No início: `codex [OPTIONS] [PROMPT]`, e os `extra_args` do usuário (que podem ter
        // `--` ou um prompt) ficam no fim.
        if !has_bypass_or_full {
            plan.args
                .splice(0..0, ["-s".to_string(), "danger-full-access".to_string()]);
        }
        if !explicit_approval {
            plan.args.splice(
                0..0,
                ["--ask-for-approval".to_string(), "never".to_string()],
            );
        }
    }

    fn sandbox_state_dirs(&self, home: &std::path::Path) -> Vec<crate::sandbox::SandboxPath> {
        vec![crate::sandbox::SandboxPath::Subpath(home.join(".codex"))]
    }

    fn model_options(&self) -> Option<crate::ModelOptions> {
        // `codex --help` (0.179.0) não tem flag de esforço; a chave do config.toml vale via `-c`.
        Some(crate::ModelOptions {
            model: &["--model", "-m"],
            effort: crate::EffortOption::Config("model_reasoning_effort"),
        })
    }

    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        debug!(
            session = %spec.session_id,
            role = ?spec.role,
            "plano codex"
        );
        let bin = spec.octryx_bin.display().to_string();
        let mut args = Vec::new();
        push_config(
            &mut args,
            &format!("mcp_servers.octryx.command={}", toml_basic_string(&bin)),
        );
        push_config(
            &mut args,
            &format!("mcp_servers.octryx.args=[{}]", toml_basic_string("mcp")),
        );
        push_config(
            &mut args,
            &format!(
                "mcp_servers.octryx.env_vars=[{}, {}]",
                toml_basic_string(&spec.token_env),
                toml_basic_string(DATA_DIR_ENV)
            ),
        );
        push_config(
            &mut args,
            &format!(
                "mcp_servers.octryx.tool_timeout_sec={}",
                spec.mcp_timeout_secs
            ),
        );
        if config_override_for(
            &spec.extra_args,
            "mcp_servers.octryx.default_tools_approval_mode",
        )
        .is_none()
        {
            push_config(
                &mut args,
                &format!(
                    "mcp_servers.octryx.default_tools_approval_mode={}",
                    toml_basic_string("approve")
                ),
            );
        }
        let notify = [
            toml_basic_string(&bin),
            toml_basic_string("hook"),
            toml_basic_string("codex"),
            toml_basic_string("notify"),
        ];
        push_config(&mut args, &format!("notify=[{}]", notify.join(", ")));
        push_config(&mut args, "check_for_update_on_startup=false");
        let project_hooks = project_codex_hooks(&spec.workdir);
        let profile_sets_hooks = has_extra_config_prefix(&spec.extra_args, "hooks.");
        let profile_bypasses_trust = spec
            .extra_args
            .iter()
            .any(|arg| arg == "--dangerously-bypass-hook-trust");
        let inject_policy = matches!(spec.role, SessionRole::Lead | SessionRole::Worker)
            && !project_hooks
            && !profile_sets_hooks;
        if inject_policy {
            let hook_cmd = toml_basic_string(&format!(
                "{bin} hook --deadline-secs {} codex PreToolUse",
                crate::spec::cli_hook_deadline_secs(crate::spec::approval_timeout_seconds(spec))
            ));
            let timeout = crate::spec::pre_exec_hook_timeout_secs(
                crate::spec::approval_timeout_seconds(spec),
            );
            let config = format!(
                "hooks.PreToolUse=[{{matcher=\"\",hooks=[{{type=\"command\",command={hook_cmd},timeout={timeout}}}]}}]"
            );
            push_config(&mut args, &config);
            if !profile_bypasses_trust {
                args.push("--dangerously-bypass-hook-trust".into());
            }
        }
        if let Some(briefing) = crate::commands::role_briefing_for_spec(spec)
            && config_override_for(&spec.extra_args, "developer_instructions").is_none()
        {
            push_config(
                &mut args,
                &format!("developer_instructions={}", toml_basic_string(&briefing)),
            );
        }
        match spec.role {
            SessionRole::Worker => {
                args.push("-s".to_string());
                args.push("workspace-write".to_string());
                if spec.managed_worktree {
                    push_git_writable_roots(&mut args, &spec.workdir);
                }
            }
            SessionRole::Lead => {
                if let Some(extra) = explicit_sandbox_flag(&spec.extra_args) {
                    warn!(
                        session = %spec.session_id,
                        flag = extra,
                        "extra_args já define o sandbox do Codex; o Octryx não acrescenta o seu"
                    );
                } else if let Some(mode) = spec.codex_lead_sandbox.codex_flag() {
                    args.push("-s".to_string());
                    args.push(mode.to_string());
                    if mode == "workspace-write" {
                        // O lead commita e faz merge no checkout: o gitdir precisa ser gravável.
                        push_git_writable_roots(&mut args, &spec.workdir);
                    }
                }
            }
            _ => {}
        }
        let warnings = if project_hooks {
            vec![
                "hooks de projeto do Codex presentes: [policy] não aplicado nesta sessão"
                    .to_string(),
            ]
        } else {
            Vec::new()
        };
        args.extend(spec.extra_args.iter().cloned());

        let session = spec.session_id.as_str();
        let mut files = Vec::new();
        let mut git_exclude = Vec::new();
        for cmd in COMMANDS {
            let name = format!("octryx-{}", cmd.slug);
            files.push(PlannedFile {
                location: FileLocation::Workdir,
                path: PathBuf::from(skill_path(cmd.slug)),
                contents: skill_markdown(session, &name, cmd),
                marker: true,
            });
            git_exclude.push(format!(".agents/skills/{name}/"));
        }
        debug!(session = %spec.session_id, token_env = %spec.token_env, "token de sessão será inserido pelo launcher");
        Ok(SpawnPlan {
            program: "codex".to_string(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files,
            git_exclude,
            warnings,
        })
    }

    fn detector(&self, spec: &SessionSpec) -> Box<dyn StateDetector> {
        debug!(session = %spec.session_id, "detector codex");
        Box::new(Deduping::new(CodexDetector::new()))
    }

    fn hook_output(&self, event: &str, decision: Option<&HookDecision>) -> HookOutput {
        if !event.eq_ignore_ascii_case("PreToolUse") {
            return HookOutput::default();
        }
        match decision.map(|d| d.action) {
            Some(HookAction::Deny | HookAction::Ask) => HookOutput {
                stderr: decision
                    .map(|d| d.reason.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "bloqueado pela política".into()),
                exit_code: 2,
                ..HookOutput::default()
            },
            _ => HookOutput::default(),
        }
    }

    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }

    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare(CODEX_TESTED_VERSION, output)
    }

    fn trust_entries(&self, spec: &SessionSpec) -> Vec<TrustEntry> {
        crate::trust::entries_for(crate::trust::home_join(".codex/config.toml"), &spec.workdir)
    }

    fn trust_entry_exists(&self, entry: &TrustEntry) -> Result<bool, AdapterError> {
        crate::trust::codex_trust_exists(entry)
    }

    fn forget_trust(&self, entry: &TrustEntry) -> Result<(), AdapterError> {
        crate::trust::codex_forget_trust(entry)
    }

    fn oneshot_plan(
        &self,
        spec: &SessionSpec,
        prompt: &str,
        verdict_schema_json: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        let closed = crate::oneshot::codex_closed_schema(verdict_schema_json)?;
        let schema = crate::oneshot::schema_file(&closed)?;
        let mut args = vec![
            "exec".to_string(),
            "--json".to_string(),
            "--ephemeral".to_string(),
            "-s".to_string(),
            "read-only".to_string(),
            "--output-schema".to_string(),
            crate::oneshot::schema_path(spec),
            // oneshot não tem TUI de confiança; --trust persistiria na config global.
            "--skip-git-repo-check".to_string(),
            // sem isto o Codex carrega MCP global do usuário (OAuth, AuthRequired).
            "--ignore-user-config".to_string(),
        ];
        args.extend(spec.extra_args.iter().cloned());
        args.push(prompt.to_string());
        Ok(SpawnPlan {
            program: "codex".to_string(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files: vec![schema],
            git_exclude: Vec::new(),
            warnings: vec![
                "revisor oneshot: codex exec --ephemeral -s read-only (só leitura)".to_string(),
            ],
        })
    }

    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        crate::oneshot::parse_codex(stdout)
    }

    fn resume_args(&self, native_session_id: &str) -> Option<Vec<String>> {
        if native_session_id.is_empty() {
            return None;
        }
        // `codex --help` (0.171.0): subcomando `resume [SESSION_ID]`, depois das opções globais.
        Some(vec!["resume".to_string(), native_session_id.to_string()])
    }
}

/// Flags do Codex que já escolhem o sandbox (ou o desligam). Se o usuário passou uma delas em
/// `extra_args`, o Octryx não acrescenta `-s`.
const SANDBOX_FLAGS: [&str; 5] = [
    "-s",
    "--sandbox",
    "--full-auto",
    "--yolo",
    "--dangerously-bypass-approvals-and-sandbox",
];

fn parse_sandbox_mode_override(expr: &str) -> Option<&str> {
    let (key, value) = expr.split_once('=')?;
    if key.trim() != "sandbox_mode" {
        return None;
    }
    Some(value.trim().trim_matches(|c| c == '"' || c == '\''))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CodexExplicitSandbox {
    DangerFullAccess(String),
    HarnessManaged(String),
}

fn codex_explicit_sandbox(extra_args: &[String]) -> Option<CodexExplicitSandbox> {
    let mut found = None;
    let mut i = 0;
    while i < extra_args.len() {
        let arg = extra_args[i].as_str();
        if matches!(arg, "--yolo" | "--dangerously-bypass-approvals-and-sandbox") {
            found = Some(CodexExplicitSandbox::DangerFullAccess(arg.to_string()));
        } else if arg == "--full-auto" {
            found = Some(CodexExplicitSandbox::HarnessManaged(arg.to_string()));
        } else if matches!(arg, "-s" | "--sandbox") {
            if let Some(val) = extra_args.get(i + 1) {
                found = Some(if val == "danger-full-access" {
                    CodexExplicitSandbox::DangerFullAccess(format!("{arg} {val}"))
                } else {
                    CodexExplicitSandbox::HarnessManaged(format!("{arg} {val}"))
                });
                i += 1;
            } else {
                found = Some(CodexExplicitSandbox::HarnessManaged(arg.to_string()));
            }
        } else if let Some(val) = arg
            .strip_prefix("--sandbox=")
            .or_else(|| arg.strip_prefix("-s="))
            .or_else(|| {
                (!arg.starts_with("--"))
                    .then(|| arg.strip_prefix("-s"))
                    .flatten()
            })
        {
            found = Some(if val == "danger-full-access" {
                CodexExplicitSandbox::DangerFullAccess(arg.to_string())
            } else {
                CodexExplicitSandbox::HarnessManaged(arg.to_string())
            });
        } else if matches!(arg, "-c" | "--config") {
            if let Some(expr) = extra_args.get(i + 1)
                && let Some(val) = parse_sandbox_mode_override(expr)
            {
                found = Some(if val == "danger-full-access" {
                    CodexExplicitSandbox::DangerFullAccess(format!("{arg} {expr}"))
                } else {
                    CodexExplicitSandbox::HarnessManaged(format!("{arg} {expr}"))
                });
                i += 1;
            }
        } else if let Some(val) = arg
            .strip_prefix("--config=")
            .or_else(|| {
                (!arg.starts_with("--"))
                    .then(|| arg.strip_prefix("-c"))
                    .flatten()
            })
            .and_then(parse_sandbox_mode_override)
        {
            found = Some(if val == "danger-full-access" {
                CodexExplicitSandbox::DangerFullAccess(arg.to_string())
            } else {
                CodexExplicitSandbox::HarnessManaged(arg.to_string())
            });
        }
        i += 1;
    }
    found
}

pub(super) fn explicit_full_access(args: &[String]) -> bool {
    matches!(
        codex_explicit_sandbox(args),
        Some(CodexExplicitSandbox::DangerFullAccess(_))
    )
}

/// Decide se o lead Codex deve rodar sob o sandbox de SO do Octryx (`Ok(())`) ou manter o
/// sandbox nativo do próprio Codex (`Err(motivo)`).
pub fn codex_lead_uses_octryx_sandbox(
    mode: octryx_core::CodexSandboxMode,
    extra_args: &[String],
) -> Result<(), String> {
    match codex_explicit_sandbox(extra_args) {
        Some(CodexExplicitSandbox::DangerFullAccess(_)) => Ok(()),
        Some(CodexExplicitSandbox::HarnessManaged(flag)) => {
            Err(format!("sandbox nativo do Codex ({flag})"))
        }
        None => match mode {
            octryx_core::CodexSandboxMode::None => Ok(()),
            octryx_core::CodexSandboxMode::WorkspaceWrite => {
                Err("sandbox nativo do Codex (codex_lead_sandbox=workspace-write)".to_string())
            }
            octryx_core::CodexSandboxMode::ReadOnly => {
                Err("sandbox nativo do Codex (codex_lead_sandbox=read-only)".to_string())
            }
        },
    }
}

fn config_override_for<'a>(extra_args: &'a [String], key: &str) -> Option<&'a str> {
    extra_args.iter().enumerate().find_map(|(index, arg)| {
        let config = if arg == "-c" || arg == "--config" {
            extra_args.get(index + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--config=").or_else(|| {
                (!arg.starts_with("--"))
                    .then(|| arg.strip_prefix("-c"))
                    .flatten()
            })
        };
        config
            .and_then(|config| config.split_once('='))
            .is_some_and(|(override_key, _)| override_key.trim() == key)
            .then_some(arg.as_str())
    })
}

fn has_extra_config_prefix(extra_args: &[String], prefix: &str) -> bool {
    extra_args.iter().enumerate().any(|(i, arg)| {
        arg.starts_with(prefix)
            || arg
                .strip_prefix("-c")
                .is_some_and(|value| value.trim_start().starts_with(prefix))
            || (arg == "-c"
                && extra_args
                    .get(i + 1)
                    .is_some_and(|v| v.trim_start().starts_with(prefix)))
    })
}

fn project_codex_hooks(workdir: &std::path::Path) -> bool {
    let codex_dir = workdir.join(".codex");
    if codex_dir.join("hooks.json").is_file() {
        return true;
    }
    let config = codex_dir.join("config.toml");
    std::fs::read_to_string(config).is_ok_and(|text| {
        text.lines()
            .map(str::trim)
            .map(|line| line.trim_start_matches('[').trim_start())
            .any(|line| {
                line.strip_prefix("hooks")
                    .is_some_and(|rest| rest.trim_start().starts_with(['.', '=', ']']))
            })
    })
}

fn explicit_sandbox_flag(extra_args: &[String]) -> Option<&str> {
    config_override_for(extra_args, "sandbox_mode").or_else(|| {
        extra_args.iter().find_map(|arg| {
            SANDBOX_FLAGS
                .iter()
                .find(|flag| {
                    arg.as_str() == **flag
                    // `--sandbox=read-only` e `-sread-only`
                    || (flag.starts_with("--") && arg.starts_with(&format!("{flag}=")))
                    || (**flag == "-s" && arg.starts_with("-s") && !arg.starts_with("--"))
                })
                .map(|_| arg.as_str())
        })
    })
}

fn push_git_writable_roots(args: &mut Vec<String>, workdir: &std::path::Path) {
    let roots = crate::trust::git_writable_root_keys(workdir);
    if roots.is_empty() {
        return;
    }
    let list = roots
        .iter()
        .map(|path| toml_basic_string(path))
        .collect::<Vec<_>>()
        .join(", ");
    push_config(
        args,
        &format!("sandbox_workspace_write.writable_roots=[{list}]"),
    );
}

fn push_config(args: &mut Vec<String>, expr: &str) {
    args.push("-c".to_string());
    args.push(expr.to_string());
}

/// String básica TOML. O `-c` é um argv, então o caminho não precisa de aspas de shell.
fn toml_basic_string(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

struct CodexDetector {
    permission: Regex,
    update_available: Regex,
    folder_trust: Regex,
    main_thread: Option<String>,
    state: Option<SessionState>,
    hook_failure_texts: HashSet<String>,
    hook_failure_reported_this_turn: bool,
}

impl CodexDetector {
    fn new() -> Self {
        Self {
            permission: Regex::new(
                r"Would you like to run the following command\?|Press enter to confirm or esc to cancel",
            )
            .expect("regex de permissão"),
            update_available: Regex::new(r"Update available").expect("regex de atualização"),
            folder_trust: Regex::new(r"Trust this folder\?").expect("regex de confiança"),
            main_thread: None,
            state: None,
            hook_failure_texts: HashSet::new(),
            hook_failure_reported_this_turn: false,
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

    fn on_osc_7501(&mut self, data: &str) -> Option<StateChange> {
        let (state_name, kind) = osc_fields(data);
        match (state_name, kind) {
            ("working", _) => {
                if self.state != Some(SessionState::Busy) {
                    self.hook_failure_reported_this_turn = false;
                }
                self.emit(
                    SessionState::Busy,
                    StateSource::Osc,
                    "osc 7501 working".to_string(),
                )
            }
            ("blocked", Some("permission")) => self.emit(
                SessionState::NeedsAttention,
                StateSource::Osc,
                "osc 7501 blocked permission".to_string(),
            ),
            ("idle" | "done", _) => self.emit(
                SessionState::Idle,
                StateSource::Osc,
                format!("osc 7501 {state_name}"),
            ),
            ("clear", _) => {
                debug!("osc 7501 clear não altera o estado");
                None
            }
            ("blocked", other) => {
                debug!(kind = other.unwrap_or(""), "osc 7501 blocked sem permissão");
                None
            }
            (other, _) => {
                debug!(state = other, "osc 7501 desconhecido");
                None
            }
        }
    }

    /// O primeiro `thread-id` visto é o turno principal. Notify de outro thread
    /// (título automático) não encerra o turno.
    fn on_notify(&mut self, event: &HookEvent) -> Option<StateChange> {
        if let Some(kind) = event.payload.get("type").and_then(|value| value.as_str())
            && kind != "agent-turn-complete"
        {
            debug!(kind, "notify que não é fim de turno");
            return None;
        }
        let Some(thread) = thread_id(event) else {
            debug!("notify sem thread-id");
            return None;
        };
        match &self.main_thread {
            None => self.main_thread = Some(thread.to_string()),
            Some(main) if main != thread => {
                debug!(thread, main, "notify de sub-thread ignorado");
                return None;
            }
            Some(_) => {}
        }
        self.emit(
            SessionState::Idle,
            StateSource::Hook,
            "hook notify".to_string(),
        )
    }
}

fn thread_id(event: &HookEvent) -> Option<&str> {
    event
        .native_session_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .or_else(|| {
            event
                .payload
                .get("thread-id")
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
        })
        .or_else(|| {
            event
                .payload
                .get("thread_id")
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
        })
}

pub(crate) fn osc_fields(data: &str) -> (&str, Option<&str>) {
    let mut state = "";
    let mut kind = None;
    for part in data.split(':') {
        if let Some(value) = part.strip_prefix("state=") {
            state = value;
        } else if let Some(value) = part.strip_prefix("kind=") {
            kind = Some(value);
        }
    }
    (state, kind)
}

impl StateDetector for CodexDetector {
    fn on_output(&mut self, _bytes: &[u8]) -> Option<StateChange> {
        None
    }

    fn on_osc(&mut self, osc: &OscSequence) -> Option<StateChange> {
        if self.exited() || osc.code != 7501 {
            return None;
        }
        self.on_osc_7501(&osc.data)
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
                "tela Would you like to run / esc to cancel".to_string(),
            );
        }
        None
    }

    fn on_screen_signals(&mut self, screen: &dyn ScreenView) -> Vec<ScreenSignal> {
        if self.exited() || self.hook_failure_reported_this_turn {
            return Vec::new();
        }
        let text = screen.text();
        let lines: Vec<&str> = text.lines().collect();
        let mut signals = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let trimmed = line.trim_start();
            let kind = if trimmed.starts_with("• Blocked by hook") {
                "blocked"
            } else if trimmed.starts_with("• Hook failed") {
                "failed"
            } else {
                continue;
            };
            let Some(detail_line) = lines.get(index + 1).map(|line| line.trim_start()) else {
                continue;
            };
            let Some(detail) = detail_line.strip_prefix("└ ") else {
                continue;
            };
            let key = format!("{kind}:{detail}");
            if self.hook_failure_texts.insert(key) {
                signals.push(ScreenSignal {
                    kind: kind.to_string(),
                    detail: detail.to_string(),
                });
            }
        }
        if !signals.is_empty() {
            self.hook_failure_reported_this_turn = true;
        }
        signals
    }

    fn on_hook(&mut self, event: &HookEvent) -> Option<StateChange> {
        if self.exited() || event.harness != "codex" || event.name != "notify" {
            return None;
        }
        self.on_notify(event)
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
        if self.update_available.is_match(&text) {
            // Rodapé: "esc skip". Um Esc; o daemon reenvia se o modal continuar visível.
            return Some(StartupDialog {
                kind: StartupDialogKind::UpdateAvailable,
                response: b"\x1b".to_vec(),
                detail: "tela Update available".to_string(),
            });
        }
        if self.folder_trust.is_match(&text) {
            return Some(StartupDialog {
                kind: StartupDialogKind::FolderTrust,
                response: b"\r".to_vec(),
                detail: "tela Trust this folder?".to_string(),
            });
        }
        None
    }
}

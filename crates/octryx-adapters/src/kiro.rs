//! Adapter do Kiro CLI 3.8.

use std::fs;
use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::json;
use std::time::Duration;

use crate::adapter::HookOutput;
use crate::adapter::{Adapter, VersionCheck};
use crate::detect::{Deduping, StateDetector};
use crate::error::AdapterError;
use crate::marker::contents_have_marker;
use crate::plan::{FileLocation, PlannedFile, SpawnPlan};
use crate::spec::SessionSpec;
use octryx_core::SessionRole;
use octryx_core::api::{HookAction, HookDecision};
use octryx_core::{OscSequence, ScreenView, SessionState, StateChange, StateSource};

pub const KIRO_TESTED_VERSION: &str = "3.14.0";

#[derive(Debug, Default, Clone, Copy)]
pub struct KiroAdapter;

impl KiroAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Adapter for KiroAdapter {
    fn id(&self) -> &str {
        "kiro"
    }

    fn credential_paths(&self) -> &'static [&'static str] {
        &[
            ".kiro/secrets.json",
            "Library/Application Support/kiro-cli/data.sqlite3",
            "Library/Application Support/kiro-cli/data.sqlite3-wal",
            "Library/Application Support/kiro-cli/data.sqlite3-shm",
            ".local/share/kiro-cli/data.sqlite3",
            ".local/share/kiro-cli/data.sqlite3-wal",
            ".local/share/kiro-cli/data.sqlite3-shm",
        ]
    }

    fn accepts_input_while_busy(&self) -> bool {
        false
    }

    fn sandbox_state_dirs(&self, home: &std::path::Path) -> Vec<crate::sandbox::SandboxPath> {
        vec![
            crate::sandbox::SandboxPath::Subpath(home.join(".kiro")),
            crate::sandbox::SandboxPath::Subpath(home.join("Library/Application Support/kiro-cli")),
        ]
    }

    fn model_options(&self) -> Option<crate::ModelOptions> {
        Some(crate::ModelOptions::FLAGS)
    }

    fn prepare(&self, spec: &SessionSpec) -> Result<SpawnPlan, AdapterError> {
        let name = agent_name(spec.role);
        let relative = PathBuf::from(format!(".kiro/agents/{name}.json"));
        let absolute = spec.workdir.join(&relative);
        let mut files = Vec::new();
        let mut git_exclude = vec![
            relative.display().to_string(),
            format!("{}.bak", relative.display()),
        ];
        let mut warnings = Vec::new();
        if absolute.exists() {
            // Um agente gerado por outra sessão do Octryx (marcador `_octryx`, por exemplo de
            // uma sessão que caiu antes do cleanup) é substituído: o nome é por papel e a
            // retomada precisa dele. Arquivo sem marcador é do usuário e fica intacto.
            let owned = fs::read_to_string(&absolute).is_ok_and(|s| {
                contents_have_marker(&s, spec.session_id.as_str())
                    || serde_json::from_str::<serde_json::Value>(&s)
                        .is_ok_and(|v| v.get("_octryx").is_some_and(serde_json::Value::is_string))
            });
            if !owned {
                warnings.push(format!(
                    "{} já existe sem o marcador do Octryx; arquivo preservado",
                    absolute.display()
                ));
            } else {
                files.push(agent_file(relative.clone(), agent_json(spec, &name)?));
            }
        } else {
            let contents = agent_json(spec, &name)?;
            files.push(agent_file(relative.clone(), contents));
        }
        let mut args = vec![
            "chat".into(),
            "--agent-engine".into(),
            "v3".into(),
            "--trust-workspace".into(),
            "--agent".into(),
            name,
        ];
        args.extend(spec.extra_args.iter().cloned());
        Ok(SpawnPlan {
            program: "kiro-cli".into(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files,
            git_exclude: std::mem::take(&mut git_exclude),
            warnings,
        })
    }

    fn detector(&self, _spec: &SessionSpec) -> Box<dyn StateDetector> {
        // Uma única deduplicação para bytes, hooks e OSC. Um detector genérico
        // aninhado desconhece o stop e suprime o Busy do próximo turno.
        Box::new(Deduping::new(KiroDetector {
            osc_working: false,
            turn_active: false,
            osc_wait: false,
            awaiting_permission: false,
            exited: false,
        }))
    }
    fn hook_output(&self, event: &str, decision: Option<&HookDecision>) -> HookOutput {
        if !event.eq_ignore_ascii_case("preToolUse") {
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
    fn resume_args(&self, id: &str) -> Option<Vec<String>> {
        (!id.is_empty()).then(|| vec!["--resume-id".into(), id.into()])
    }
    /// O Kiro 3.8.2 segura a conversa por até um minuto depois de o terminal fechar e recusa
    /// `--resume-id` nesse intervalo ("The session's lock is held by a running process").
    fn native_resume_lease(&self, home: &std::path::Path, id: &str) -> Option<std::path::PathBuf> {
        let safe = !id.is_empty()
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        safe.then(|| {
            home.join(".kiro/session-leases")
                .join(format!("{id}.lease"))
        })
    }
    fn oneshot_plan(
        &self,
        spec: &SessionSpec,
        prompt: &str,
        verdict_schema_json: &str,
    ) -> Result<SpawnPlan, AdapterError> {
        let name = agent_name(SessionRole::Reviewer);
        let path = PathBuf::from(format!(".kiro/agents/{name}.json"));
        let agent = serde_json::to_string_pretty(&json!({
            "name": name, "description": format!("Octryx read-only reviewer {}", spec.session_id),
            // Aceito pelo esquema, mas o Kiro 3.13 (motor v3) ainda carrega ~/.kiro/settings/mcp.json
            // (medido nos logs da sessão): mantido para o motor v2 e por não custar nada.
            "includeMcpJson": false,
            // Forma nativa da V3 (medido no 3.8.2): o Kiro carrega sem reescrever o arquivo, o
            // que é obrigatório porque o revisor roda com o worktree só leitura no sandbox (o
            // formato legado com `allowedTools` sai com "needs upgrading", código 4).
            "tools": ["read", "grep", "glob"],
            "permissions": {"rules": [{"capability": "fs_read", "effect": "allow"}]},
            "_octryx": spec.session_id
        }))
        .map_err(|e| AdapterError::InvalidAdapter {
            reason: e.to_string(),
        })?;
        let mut args: Vec<String> = vec![
            "chat".into(),
            "--no-interactive".into(),
            "--agent-engine".into(),
            "v3".into(),
            "--workspace-trust".into(),
            "trusted".into(),
            "--agent".into(),
            name,
        ];
        args.extend(spec.extra_args.iter().cloned());
        args.push(format!(
            "{}\n\nJSON Schema do veredito:\n{}",
            prompt, verdict_schema_json
        ));
        Ok(SpawnPlan {
            program: "kiro-cli".into(),
            args,
            env: crate::plan::token_and_shell_env(&spec.token_env),
            files: vec![agent_file(path.clone(), agent)],
            git_exclude: vec![
                path.display().to_string(),
                format!("{}.bak", path.display()),
            ],
            warnings: vec!["revisor Kiro oneshot: tools read, grep, glob (só leitura)".into()],
        })
    }
    fn parse_oneshot_output(&self, stdout: &str) -> Result<String, AdapterError> {
        crate::oneshot::parse_agy(stdout)
    }
    fn version_args(&self) -> &'static [&'static str] {
        &["--version"]
    }
    fn check_version(&self, output: &str) -> VersionCheck {
        VersionCheck::compare(KIRO_TESTED_VERSION, output)
    }
}

static KIRO_PROMPT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"›\s+ask a question or describe a task").expect("prompt do Kiro")
});

// Um log de tool_call_approval ou um erro de permissão por si só não é um pedido.
// Procure as duas opções do menu perto do rodapé, sem gravar o texto da tela.
fn permission_menu(screen: &dyn ScreenView) -> bool {
    static OPTIONS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?im)^[^\p{L}\n]*allow once\b[^\n]*(?:\n[^\n]*){0,3}\n[^\p{L}\n]*(?:deny|reject)\b",
        )
        .expect("opções de permissão do Kiro")
    });
    let (_, rows) = screen.size();
    let footer = (rows.saturating_sub(8)..rows)
        .map(|row| screen.row_text(row))
        .collect::<Vec<_>>()
        .join("\n");
    OPTIONS.is_match(&footer) && !KIRO_PROMPT.is_match(&footer)
}

struct KiroDetector {
    turn_active: bool,
    osc_wait: bool,
    awaiting_permission: bool,
    exited: bool,
    osc_working: bool,
}
impl StateDetector for KiroDetector {
    fn on_output(&mut self, b: &[u8]) -> Option<StateChange> {
        if self.exited
            || self.awaiting_permission
            || self.osc_wait
            || b.iter().all(u8::is_ascii_whitespace)
        {
            return None;
        }
        Some(StateChange {
            state: SessionState::Busy,
            source: StateSource::Screen,
            detail: "saída do terminal".into(),
        })
    }
    fn on_osc(&mut self, o: &OscSequence) -> Option<StateChange> {
        if self.exited || o.code != 7501 {
            return None;
        }
        let state = match crate::codex::osc_fields(&o.data) {
            ("blocked", Some("permission")) => SessionState::NeedsAttention,
            ("working", _) if self.osc_wait => SessionState::Busy,
            ("idle" | "done" | "clear", _) if self.osc_wait || self.osc_working => {
                SessionState::Idle
            }
            _ => return None,
        };
        self.osc_working = state == SessionState::Busy;
        self.osc_wait = state == SessionState::NeedsAttention;
        self.awaiting_permission = false;
        self.turn_active = state != SessionState::Idle;
        Some(StateChange {
            state,
            source: StateSource::Osc,
            detail: "permissão OSC 7501".into(),
        })
    }
    fn on_screen(&mut self, s: &dyn ScreenView) -> Option<StateChange> {
        if self.exited || self.osc_wait {
            return None;
        }
        if permission_menu(s) {
            self.awaiting_permission = true;
            return Some(StateChange {
                state: SessionState::NeedsAttention,
                source: StateSource::Screen,
                detail: "Kiro aguarda permissão para uma ferramenta".into(),
            });
        }
        let was_waiting = std::mem::take(&mut self.awaiting_permission);
        // Um prompt antigo pode continuar visível enquanto o turno trabalha.
        if self.turn_active {
            return was_waiting.then(|| StateChange {
                state: SessionState::Busy,
                source: StateSource::Screen,
                detail: "menu fechado durante o turno".into(),
            });
        }
        let text = s.text();
        let prompt = KIRO_PROMPT.is_match(&text);
        (was_waiting || prompt || !text.trim().is_empty()).then(|| StateChange {
            state: if prompt {
                SessionState::Idle
            } else {
                SessionState::Busy
            },
            source: StateSource::Screen,
            detail: if prompt {
                "prompt do Kiro"
            } else {
                "tela sem prompt"
            }
            .into(),
        })
    }
    fn on_hook(&mut self, e: &crate::hook::HookEvent) -> Option<StateChange> {
        if self.exited {
            return None;
        }
        let state = match e.name.to_ascii_lowercase().as_str() {
            // `agentSpawn` chega no primeiro turno, depois do prompt (medido no 3.8.2): não
            // é sinal de ociosidade.
            "stop" => SessionState::Idle,
            "userpromptsubmit" | "pretooluse" => SessionState::Busy,
            _ => return None,
        };
        self.awaiting_permission = false;
        self.osc_wait = false;
        self.osc_working = false;
        self.turn_active = state == SessionState::Busy;
        Some(StateChange {
            state,
            source: StateSource::Hook,
            detail: format!("Kiro {}", e.name),
        })
    }
    fn on_silence(&mut self, d: Duration) -> Option<StateChange> {
        if self.awaiting_permission || self.osc_wait || self.turn_active {
            return None;
        }
        (!self.exited && d >= Duration::from_secs(2)).then(|| StateChange {
            state: SessionState::Idle,
            source: StateSource::Silence,
            detail: "silêncio fora do turno".into(),
        })
    }
    fn on_exit(&mut self, c: Option<i32>) -> Option<StateChange> {
        self.exited = true;
        Some(StateChange {
            state: SessionState::Exited { code: c },
            source: StateSource::Process,
            detail: "exit".into(),
        })
    }
}

/// Nome estável por papel: na retomada (`--resume-id`) o Kiro 3.8.2 usa o agente gravado na
/// conversa e ignora `--agent`; se o arquivo daquele nome não existir, cai no agente padrão,
/// sem os hooks e sem o MCP do Octryx (medido na EXEC-014). Com o nome por papel, a sessão
/// retomada recria o mesmo arquivo. Cada worker tem o próprio worktree.
fn agent_name(role: SessionRole) -> String {
    let role = match role {
        SessionRole::Lead => "lead",
        SessionRole::Worker => "worker",
        SessionRole::Reviewer => "reviewer",
    };
    format!("octryx-{role}")
}

fn agent_file(path: PathBuf, contents: String) -> PlannedFile {
    PlannedFile {
        location: FileLocation::Workdir,
        path,
        contents,
        marker: true,
    }
}

fn agent_json(spec: &SessionSpec, name: &str) -> Result<String, AdapterError> {
    let bin = shell_quote(&spec.octryx_bin.display().to_string());
    let approval = crate::spec::approval_timeout_seconds(spec);
    let hooks = ["agentSpawn", "userPromptSubmit", "preToolUse", "stop", "postToolUse"].into_iter().enumerate().map(|(i, event)| {
        let (command,timeout)=match event {
            "preToolUse"=>(format!("{bin} hook --deadline-secs {} kiro {event}",crate::spec::cli_hook_deadline_secs(approval)),crate::spec::pre_exec_hook_timeout_secs(approval)),
            // O marco de fim não precisa do resultado nem dos argumentos.
            "postToolUse"=>(format!("printf '{{}}' | {bin} hook kiro {event}"),10),
            _=>(format!("{bin} hook kiro {event}"),10),
        };
        json!({"name":format!("octryx-{i}-{event}"),"trigger":event,"matcher":"*","action":{"type":"command","command":command},"timeout":timeout})
    }).collect::<Vec<_>>();
    // Forma nativa da V3 (`permissions.rules`, sem `allowedTools`): o Kiro 3.8.2 carrega sem
    // reescrever o arquivo nem criar `.bak`. Libera tudo: o guardrail é o hook `preToolUse`
    // + sandbox de SO, e o MCP do Octryx já restringe as tools pelo papel do token.
    let permissions = json!({"rules": [{"capability": "all", "effect": "allow"}]});
    let mut value = json!({"name":name,"description":format!("Octryx session {}", spec.session_id),"includeMcpJson":false,"tools":["*"],"permissions":permissions,"mcpServers":{"octryx":{"command":spec.octryx_bin.display().to_string(),"args":["mcp"]}},"hooks":hooks,"_octryx":spec.session_id});
    if let Some(mut briefing) = crate::commands::role_briefing_for_spec(spec) {
        if spec.role == SessionRole::Worker {
            briefing.push_str("\nUse o TMPDIR privado da sessão para artefatos temporários. Consulte o caminho com printenv TMPDIR e use o caminho absoluto nas ferramentas de arquivo. O Octryx limpa a pasta ao encerrar a sessão. Não use /tmp compartilhado nem remova pastas recursivamente para limpar testes. Em caso de worker_write_scope, corrija o destino uma vez. Se persistir, relate o bloqueio ao lead. Para aprovação pendente, aguarde a decisão sem repetir o comando.");
        }
        value["prompt"] = json!(briefing);
    }
    serde_json::to_string_pretty(&value).map_err(|e| AdapterError::InvalidAdapter {
        reason: e.to_string(),
    })
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::{SessionId, SessionRole};
    use std::path::Path;

    fn spec(workdir: &Path) -> SessionSpec {
        SessionSpec::new(
            SessionId::new("sess-k1").unwrap(),
            SessionRole::Worker,
            workdir,
            workdir.join("session"),
            "/usr/local/bin/octryx",
            "OCTRYX_SESSION_TOKEN",
        )
    }

    #[test]
    fn session_agent_prompt_carries_the_role_briefing() {
        let dir = tempfile::tempdir().unwrap();
        let mut lead = spec(dir.path());
        lead.role = SessionRole::Lead;
        let plan = KiroAdapter.prepare(&lead).unwrap();
        let agent: serde_json::Value = serde_json::from_str(&plan.files[0].contents).unwrap();
        assert_eq!(agent["includeMcpJson"], false);
        assert!(agent["prompt"].as_str().unwrap().contains("LEAD"));
        let plan = KiroAdapter.prepare(&spec(dir.path())).unwrap();
        let agent: serde_json::Value = serde_json::from_str(&plan.files[0].contents).unwrap();
        assert_eq!(agent["includeMcpJson"], false);
        assert!(agent["prompt"].as_str().unwrap().contains("WORKER"));
    }

    #[test]
    fn plan_writes_universal_session_agent_and_excludes_agent_and_backup() {
        let dir = tempfile::tempdir().unwrap();
        let plan = KiroAdapter.prepare(&spec(dir.path())).unwrap();
        assert_eq!(plan.program, "kiro-cli");
        assert!(plan.args.windows(2).any(|a| a == ["--agent-engine", "v3"]));
        assert!(plan.args.iter().any(|a| a == "--trust-workspace"));
        let file = &plan.files[0];
        let agent: serde_json::Value = serde_json::from_str(&file.contents).unwrap();
        assert_eq!(agent["name"], "octryx-worker");
        assert_eq!(agent["includeMcpJson"], false);
        assert_eq!(agent["mcpServers"]["octryx"]["args"][0], "mcp");
        assert_eq!(agent["hooks"].as_array().unwrap().len(), 5);
        assert_eq!(agent["_octryx"], "sess-k1");
        assert!(agent.get("allowedTools").is_none());
        assert_eq!(
            agent["permissions"]["rules"][0],
            serde_json::json!({"capability": "all", "effect": "allow"})
        );
        assert!(agent["hooks"].as_array().unwrap().iter().any(|h| {
            h["trigger"] == "preToolUse"
                && h["action"]["command"]
                    .as_str()
                    .is_some_and(|c| c.ends_with("hook --deadline-secs 310 kiro preToolUse"))
        }));
        assert!(
            plan.git_exclude
                .iter()
                .any(|p| p.ends_with("octryx-worker.json"))
        );
        assert!(
            plan.git_exclude
                .iter()
                .any(|p| p.ends_with("octryx-worker.json.bak"))
        );
    }

    #[test]
    fn reviewer_agent_disables_global_mcp_json() {
        let dir = tempfile::tempdir().unwrap();
        let plan = KiroAdapter
            .oneshot_plan(&spec(dir.path()), "review", "{}")
            .unwrap();
        let agent: serde_json::Value = serde_json::from_str(&plan.files[0].contents).unwrap();
        assert_eq!(agent["includeMcpJson"], false);
    }

    #[test]
    fn plan_replaces_an_agent_left_by_another_octryx_session() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(".kiro/agents/octryx-worker.json");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(
            &target,
            "{\"name\":\"octryx-worker\",\"_octryx\":\"sess-old\"}",
        )
        .unwrap();
        let plan = KiroAdapter.prepare(&spec(dir.path())).unwrap();
        assert_eq!(plan.files.len(), 1);
        assert!(plan.files[0].contents.contains("sess-k1"));
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn plan_preserves_unmarked_existing_session_agent() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join(".kiro/agents/octryx-worker.json");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "{\"name\":\"mine\"}").unwrap();
        let plan = KiroAdapter.prepare(&spec(dir.path())).unwrap();
        assert!(plan.files.is_empty());
        assert!(plan.warnings.iter().any(|w| w.contains("preservado")));
        assert_eq!(fs::read_to_string(target).unwrap(), "{\"name\":\"mine\"}");
    }

    #[test]
    fn cleanup_removes_generated_agent_backup_with_its_marker() {
        let dir = tempfile::tempdir().unwrap();
        let spec = spec(dir.path());
        let mut plan = KiroAdapter.prepare(&spec).unwrap();
        plan.git_exclude.clear();
        crate::plan::materialize(&plan, &spec).unwrap();
        let backup = dir.path().join(".kiro/agents/octryx-worker.json.bak");
        fs::write(&backup, plan.files[0].contents.clone()).unwrap();
        crate::plan::cleanup(&plan, &spec).unwrap();
        assert!(!backup.exists());
        assert!(!dir.path().join(".kiro/agents/octryx-worker.json").exists());
    }

    #[test]
    #[ignore = "requer kiro-cli instalado e autenticado"]
    fn validate_native_kiro_agent() {
        let dir = tempfile::tempdir().unwrap();
        let plan = KiroAdapter.prepare(&spec(dir.path())).unwrap();
        let path = dir.path().join("octryx-worker.json");
        std::fs::write(&path, &plan.files[0].contents).unwrap();
        for args in [
            vec!["agent", "validate", "--path", "octryx-worker.json"],
            vec!["chat", "--help"],
        ] {
            let out = std::process::Command::new("kiro-cli")
                .current_dir(dir.path())
                .args(&args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            if args[0] == "chat" {
                let help = String::from_utf8_lossy(&out.stdout);
                for flag in ["--resume-id", "--agent-engine", "--trust-workspace"] {
                    assert!(help.contains(flag), "{flag}");
                }
            }
        }
    }

    #[test]
    fn version_matches_measured_kiro() {
        assert!(
            KiroAdapter
                .check_version("kiro-cli 3.14.0")
                .warning
                .is_none()
        );
    }

    #[test]
    fn kiro_hook_output_maps_decisions_and_ignores_other_events() {
        let deny = HookDecision {
            action: HookAction::Deny,
            reason: "blocked".into(),
            rule: None,
        };
        let out = KiroAdapter.hook_output("PreToolUse", Some(&deny));
        assert_eq!(out.exit_code, 2);
        assert_eq!(out.stderr, "blocked");
        assert_eq!(KiroAdapter.hook_output("PreToolUse", None).exit_code, 0);
        let allow = HookDecision {
            action: HookAction::Allow,
            reason: String::new(),
            rule: None,
        };
        assert_eq!(
            KiroAdapter
                .hook_output("PreToolUse", Some(&allow))
                .exit_code,
            0
        );
        assert_eq!(KiroAdapter.hook_output("Stop", Some(&deny)).exit_code, 0);
    }

    #[test]
    fn resume_and_state_directories_follow_kiro_contract() {
        use crate::sandbox::SandboxPath;
        assert_eq!(
            KiroAdapter.resume_args("sess_123").unwrap(),
            ["--resume-id", "sess_123"]
        );
        assert!(KiroAdapter.resume_args("").is_none());
        let dirs = KiroAdapter.sandbox_state_dirs(Path::new("/tmp/example-home"));
        assert_eq!(
            dirs,
            vec![
                SandboxPath::Subpath(PathBuf::from("/tmp/example-home/.kiro")),
                SandboxPath::Subpath(PathBuf::from(
                    "/tmp/example-home/Library/Application Support/kiro-cli"
                ))
            ]
        );
    }

    #[test]
    fn kiro_permission_menu_requires_choices_and_recovers_when_closed() {
        struct Screen(&'static str);
        impl ScreenView for Screen {
            fn size(&self) -> (u16, u16) {
                (80, self.0.lines().count().try_into().unwrap())
            }
            fn row_text(&self, row: u16) -> String {
                self.0.lines().nth(usize::from(row)).unwrap_or("").into()
            }
            fn cursor(&self) -> (u16, u16) {
                (0, 0)
            }
        }
        let mut detector = KiroAdapter.detector(&spec(Path::new("/tmp/example")));
        let log = Screen("tool_call_approval: Permission denied\nAllow once");
        assert_eq!(detector.on_screen(&log).unwrap().state, SessionState::Busy);
        let menu = Screen("fs_write\n❯ 1. Allow once\n  2. Always allow\n  3. Deny");
        assert_eq!(
            detector.on_screen(&menu).unwrap().state,
            SessionState::NeedsAttention
        );
        assert!(detector.on_screen(&menu).is_none());
        assert!(detector.on_output(b"spinner").is_none());
        assert!(detector.on_silence(Duration::from_secs(60)).is_none());
        assert_eq!(
            detector.on_screen(&Screen("Working")).unwrap().state,
            SessionState::Busy
        );
        assert_eq!(
            detector.on_screen(&menu).unwrap().state,
            SessionState::NeedsAttention
        );
        let prompt = Screen("Allow once\nDeny\n› ask a question or describe a task");
        assert_eq!(
            detector.on_screen(&prompt).unwrap().state,
            SessionState::Idle
        );
        assert_eq!(
            detector.on_screen(&menu).unwrap().state,
            SessionState::NeedsAttention
        );
        assert_eq!(
            detector.on_screen(&prompt).unwrap().state,
            SessionState::Idle
        );
        detector.on_exit(Some(0));
        assert!(detector.on_screen(&menu).is_none());
    }

    #[test]
    fn next_turn_after_stop_and_osc_completion() {
        let mut d = KiroAdapter.detector(&spec(Path::new("/tmp/example")));
        let stop = crate::hook::parse_hook("kiro", "stop", b"{}").unwrap();
        assert_eq!(d.on_output(b"working").unwrap().state, SessionState::Busy);
        assert_eq!(d.on_hook(&stop).unwrap().state, SessionState::Idle);
        assert_eq!(d.on_output(b"next").unwrap().state, SessionState::Busy);
        for (data, expected) in [
            (
                "state=blocked:kind=permission",
                SessionState::NeedsAttention,
            ),
            ("state=working", SessionState::Busy),
            ("state=done", SessionState::Idle),
        ] {
            assert_eq!(
                d.on_osc(&OscSequence {
                    code: 7501,
                    data: data.into()
                })
                .unwrap()
                .state,
                expected
            );
        }
        assert_eq!(d.on_output(b"another").unwrap().state, SessionState::Busy);
    }

    #[test]
    fn two_virtual_turns_keep_busy_during_provider_silence() {
        let mut a = KiroAdapter.detector(&spec(Path::new("/tmp/example")));
        let mut b = KiroAdapter.detector(&spec(Path::new("/tmp/example")));
        let hook = crate::hook::parse_hook("kiro", "userPromptSubmit", b"{}").unwrap();
        for d in [&mut a, &mut b] {
            assert_eq!(d.on_hook(&hook).unwrap().state, SessionState::Busy);
            d.on_output(b"working");
        }
        for seconds in [2, 306, 927] {
            for d in [&mut a, &mut b] {
                assert!(d.on_silence(Duration::from_secs(seconds)).is_none());
            }
        }
    }

    #[test]
    fn kiro_detector_uses_lifecycle_hooks() {
        use crate::hook::parse_hook;
        for (event, expected) in [
            ("userPromptSubmit", SessionState::Busy),
            ("stop", SessionState::Idle),
        ] {
            let mut detector = KiroAdapter.detector(&spec(Path::new("/tmp/example")));
            let hook = parse_hook("kiro", event, b"{}").unwrap();
            assert_eq!(detector.on_hook(&hook).unwrap().state, expected);
        }
        let mut detector = KiroAdapter.detector(&spec(Path::new("/tmp/example")));
        let spawn = parse_hook("kiro", "agentSpawn", b"{}").unwrap();
        assert!(detector.on_hook(&spawn).is_none());
    }

    #[test]
    fn native_resume_waits_on_the_kiro_session_lease() {
        assert_eq!(
            KiroAdapter.native_resume_lease(Path::new("/tmp/example-home"), "sess_abc"),
            Some(PathBuf::from(
                "/tmp/example-home/.kiro/session-leases/sess_abc.lease"
            ))
        );
        assert!(
            KiroAdapter
                .native_resume_lease(Path::new("/tmp/example-home"), "../x")
                .is_none()
        );
    }

    #[test]
    fn reviewer_plan_is_read_only_and_uses_measured_cli_args() {
        let dir = tempfile::tempdir().unwrap();
        let plan = KiroAdapter
            .oneshot_plan(
                &spec(dir.path()),
                "review prompt",
                r#"{"type":"object","properties":{"verdict":{"type":"string"}}}"#,
            )
            .unwrap();
        assert_eq!(
            plan.args[..7],
            [
                "chat",
                "--no-interactive",
                "--agent-engine",
                "v3",
                "--workspace-trust",
                "trusted",
                "--agent"
            ]
        );
        assert!(plan.args.last().unwrap().contains("review prompt"));
        assert!(plan.args.last().unwrap().contains("JSON Schema"));
        let agent: serde_json::Value = serde_json::from_str(&plan.files[0].contents).unwrap();
        assert_eq!(agent["tools"], serde_json::json!(["read", "grep", "glob"]));
        assert!(agent.get("allowedTools").is_none());
        assert_eq!(
            agent["permissions"]["rules"],
            serde_json::json!([{"capability": "fs_read", "effect": "allow"}])
        );
        assert!(agent.get("hooks").is_none());
        assert!(agent.get("mcpServers").is_none());
        assert!(
            plan.git_exclude
                .iter()
                .any(|p| p.ends_with("octryx-reviewer.json.bak"))
        );
    }

    #[test]
    fn kiro_reviewer_extracts_verdict_after_tool_lines() {
        let output = "[sandbox] Sandbox is off\n[tool] Read File\n{\"verdict\":\"approved\",\"summary\":\"ok\",\"items\":[]}\n";
        let parsed: serde_json::Value =
            serde_json::from_str(&KiroAdapter.parse_oneshot_output(output).unwrap()).unwrap();
        assert_eq!(parsed["verdict"], "approved");
    }
}

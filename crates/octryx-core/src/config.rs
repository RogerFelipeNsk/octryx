//! Tipos e serialização TOML para configuração do projeto em `octryx.toml` (§17, D23).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use crate::functions::{FunctionConfig, WorkflowConfig};

/// Nome do arquivo opcional de playbook na raiz do projeto (ao lado de `octryx.toml`).
pub const PLAYBOOK_FILE: &str = "octryx-playbook.md";

/// Limite de tamanho do `octryx-playbook.md` em bytes (32 KiB, UTF-8).
pub const PLAYBOOK_MAX_BYTES: usize = 32 * 1024;

/// Modelo inicial de `octryx-playbook.md` criado por `octryx init` (sem efeito até editar).
#[must_use]
pub fn default_playbook_template() -> &'static str {
    "\
# Octryx Playbook

<!--
Arquivo opcional versionado com orientações do projeto para o lead (`/start`).
Limite: 32 KiB (UTF-8). O playbook orienta o trabalho, mas não autoriza nada que
a política (`octryx.toml`), o papel da sessão ou o humano neguem.
Edite fora dos comentários HTML para ativar cada seção.

## Perfil por tipo de tarefa
- funcionalidade: <perfil>
- correção: <perfil>
- refatoração: <perfil>
- revisão: <perfil>

## Checks por área
- `crates/**`: `cargo test --workspace`
- `web/**`: `npm test`

## Pastas proibidas
- Não alterar `vendor/` nem arquivos gerados em `dist/`.
- Não commitar segredos nem arquivos locais de ambiente.

## Regras de merge
- O merge da branch do worker é sempre decisão do humano.
- Preferir branches curtas e tasks paralelas sem `allowed_paths` em comum.
-->
"
}

/// Configuração raiz de um repositório Octryx (`octryx.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OctryxConfig {
    /// Nome do fluxo ativo. Sem seleção, o catálogo tradicional por papel continua valendo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// Fluxos nomeados, associados a funções do projeto.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub workflows: BTreeMap<String, WorkflowConfig>,
    /// Permissões por função, separadas do perfil de execução.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub functions: BTreeMap<String, FunctionConfig>,
    /// Limites globais da execução.
    pub run: RunConfig,
    /// Guardrails determinísticos por task e run.
    pub guardrails: GuardrailsConfig,
    /// Preferências da interface no terminal.
    pub ui: UiConfig,
    /// Comportamento de pausa e checkpoint.
    pub pause: PauseConfig,
    /// Ciclo de vida do daemon local.
    pub daemon: DaemonConfig,
    /// Perfis de harnesses configurados por nome (`claude`, `codex`, `agy`, `cursor`, etc.).
    pub agents: BTreeMap<String, AgentProfile>,
    /// Configuração de papéis específicos (ex.: `reviewer`).
    pub roles: RolesConfig,
    /// Timeouts de comunicação MCP.
    pub mcp: McpConfig,
    /// Política de comandos (D26) e de modais de inicialização (D27).
    pub policy: PolicyConfig,
    pub sandbox: SandboxConfig,
    /// Notificações ao humano (Fase 4a).
    pub notify: NotifyConfig,
    /// Execução dos checks (Fase 4a).
    pub checks: ChecksConfig,
}

impl Default for OctryxConfig {
    fn default() -> Self {
        let mut agents = BTreeMap::new();
        agents.insert(
            "claude".to_string(),
            AgentProfile {
                command: "claude".to_string(),
                adapter: "claude-code".to_string(),
                model: None,
                effort: None,
                env_allow: claude_env_allow(),
                sandbox_writable: Vec::new(),
            },
        );
        agents.insert(
            "codex".to_string(),
            AgentProfile {
                command: "codex".to_string(),
                adapter: "codex".to_string(),
                model: None,
                effort: None,
                env_allow: base_env_allow(),
                sandbox_writable: Vec::new(),
            },
        );
        agents.insert(
            "agy".to_string(),
            AgentProfile {
                command: "agy".to_string(),
                adapter: "antigravity".to_string(),
                model: None,
                effort: None,
                env_allow: base_env_allow(),
                sandbox_writable: Vec::new(),
            },
        );
        agents.insert(
            "kiro".to_string(),
            AgentProfile {
                command: "kiro-cli".to_string(),
                adapter: "kiro".to_string(),
                model: None,
                effort: None,
                env_allow: claude_env_allow(),
                sandbox_writable: Vec::new(),
            },
        );
        agents.insert(
            "cursor".to_string(),
            AgentProfile {
                command: "agent".to_string(),
                adapter: "pty-generic".to_string(),
                model: None,
                effort: None,
                env_allow: claude_env_allow(),
                sandbox_writable: vec!["~/.cursor".to_string()],
            },
        );

        Self {
            workflow: None,
            workflows: BTreeMap::new(),
            functions: BTreeMap::new(),
            run: RunConfig::default(),
            guardrails: GuardrailsConfig::default(),
            ui: UiConfig::default(),
            pause: PauseConfig::default(),
            daemon: DaemonConfig::default(),
            agents,
            roles: RolesConfig::default(),
            mcp: McpConfig::default(),
            policy: PolicyConfig::default(),
            sandbox: SandboxConfig::default(),
            notify: NotifyConfig::default(),
            checks: ChecksConfig::default(),
        }
    }
}

/// Origem de cada campo efetivo (`default`, `global` ou `project`).
pub type ConfigSources = BTreeMap<String, String>;

fn read_layer(path: &Path, preview: Option<&str>) -> Result<toml::Table, String> {
    let contents;
    let raw = match preview {
        Some(raw) => raw,
        None => {
            contents = match std::fs::read_to_string(path) {
                Ok(raw) => raw,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
                    return Ok(toml::Table::new());
                }
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            &contents
        }
    };
    toml::from_str(raw).map_err(|e: toml::de::Error| format!("{}: {}", path.display(), e.message()))
}

fn overlay(base: &mut toml::Table, next: toml::Table) {
    for (key, value) in next {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(existing)), toml::Value::Table(table)) => {
                overlay(existing, table)
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
}

fn record_sources(table: &toml::Table, prefix: &str, origin: &str, sources: &mut ConfigSources) {
    for (key, value) in table {
        let name = format!("{prefix}{key}");
        if let Some(children) = value.as_table() {
            record_sources(children, &format!("{name}."), origin, sources);
        } else {
            sources.insert(name, origin.into());
        }
    }
}

impl OctryxConfig {
    #[must_use]
    pub fn global_path(home: &Path) -> PathBuf {
        home.join(".config/octryx/config.toml")
    }

    pub fn load_project(workdir: &Path) -> Result<Self, String> {
        let home = std::env::home_dir()
            .filter(|p| p.is_absolute())
            .ok_or("cannot determine home directory for global Octryx policy")?;
        Self::load_project_in(workdir, &home)
    }

    pub fn load_project_in(workdir: &Path, home: &Path) -> Result<Self, String> {
        Self::load_with_sources(workdir, home).map(|(cfg, _)| cfg)
    }

    pub fn load_with_sources(workdir: &Path, home: &Path) -> Result<(Self, ConfigSources), String> {
        Self::preview(workdir, home, None, None)
    }

    /// Valida antes de gravar. `None` lê do disco e `Some("")` simula ausência.
    pub fn preview(
        workdir: &Path,
        home: &Path,
        global: Option<&str>,
        project: Option<&str>,
    ) -> Result<(Self, ConfigSources), String> {
        let global_path = Self::global_path(home);
        let project_path = workdir.join("octryx.toml");
        let global = read_layer(&global_path, global)?;
        let project = read_layer(&project_path, project)?;
        let mut merged = toml::Table::new();
        let mut sources = ConfigSources::new();
        if !global.is_empty() {
            // Sem arquivo global, manter a substituição histórica da tabela de agentes.
            merged.insert(
                "agents".into(),
                toml::Value::try_from(Self::default().agents).map_err(|e| e.to_string())?,
            );
            overlay(&mut merged, global.clone());
        }
        let baseline =
            Self::decode(&merged).map_err(|e| format!("{}: {e}", global_path.display()))?;
        overlay(&mut merged, project.clone());
        let cfg = Self::decode(&merged).map_err(|e| format!("{}: {e}", project_path.display()))?;
        check_global_security(&global, &baseline, &cfg)?;
        cfg.check_function_ceiling(&baseline)?;
        let effective = toml::Table::try_from(&cfg).map_err(|e| e.to_string())?;
        record_sources(&effective, "", "default", &mut sources);
        record_sources(&global, "", "global", &mut sources);
        record_sources(&project, "", "project", &mut sources);
        for (field, function) in [
            ("roles.lead.profile", cfg.lead_function()),
            ("roles.reviewer.profile", cfg.reviewer_function()),
        ] {
            if let Some((name, _)) = function
                && let Some(origin) = sources.get(&format!("functions.{name}.profile")).cloned()
            {
                sources.insert(field.into(), origin);
            }
        }
        Ok((cfg, sources))
    }

    /// Serializa a configuração em formato TOML legível.
    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string_pretty(self)
    }

    /// Faz o parse de um documento `octryx.toml`.
    pub fn from_toml_str(raw: &str) -> Result<Self, toml::de::Error> {
        let table: toml::Table = toml::from_str(raw)?;
        Self::decode(&table)
    }

    fn decode(table: &toml::Table) -> Result<Self, toml::de::Error> {
        use serde::de::Error;
        let mut cfg: Self = table.clone().try_into()?;
        cfg.resolve_functions().map_err(toml::de::Error::custom)?;
        if cfg.policy.sandbox_profile == SandboxProfile::Strict {
            if let Some(allowed) = &cfg.policy.network_domains
                && !subset(&cfg.sandbox.strict.domains, allowed)
            {
                return Err(toml::de::Error::custom(
                    "sandbox.strict.domains cannot expand policy.network_domains. Run octryx sandbox setup",
                ));
            }
            let strict = table.get("sandbox").and_then(|v| v.get("strict"));
            if ["read", "write", "domains"]
                .iter()
                .any(|key| strict.and_then(|v| v.get(*key)).is_none())
                || cfg.policy.lead_sandbox == LeadSandboxMode::None
                || cfg.policy.worker_sandbox == WorkerSandboxMode::None
            {
                return Err(toml::de::Error::custom(
                    "strict requires OS sandboxing and [sandbox.strict] read, write, domains. Run octryx sandbox setup",
                ));
            }
        }
        Ok(cfg)
    }

    /// Gera o conteúdo TOML padrão criado por `octryx init` (decisão D23 / §17).
    #[must_use]
    pub fn default_template_toml() -> String {
        let raw = Self::default()
            .to_toml_string()
            .expect("configuração padrão deve serializar em TOML");
        // O padrão fica comentado: o usuário descomenta para trocar (`read-only` ou `none`).
        raw.replace(
            "[sandbox.strict]\nread = []\nwrite = []\ndomains = []",
            "# Run octryx sandbox setup to configure [sandbox.strict].",
        )
        .replace(
            "sandbox_profile = \"standard\"",
            "# sandbox_profile = \"standard\"",
        )
        .replace(
            "isolate_caches = false",
            "# isolate_caches = false\n# network_domains = [] # Deny all domains. Omit to inherit.",
        )
        .replace(
            "codex_lead_sandbox = \"workspace-write\"",
            "# codex_lead_sandbox = \"workspace-write\"  # or \"read-only\" or \"none\"",
        )
        .replace(
            "lead_sandbox = \"os\"",
            "lead_sandbox = \"os\" # os | none (use --no-sandbox per run to bypass)",
        )
        .replace(
            "lead_writable = []",
            "lead_writable = [] # Extra paths (after expanding ~) writable by the lead inside the OS sandbox.",
        )
        .replace(
            "sandbox_writable = [\"~/.cursor\"]",
            "sandbox_writable = [\"~/.cursor\"] # Add the real agent state directory here if it differs.",
        )
        .replace(
            "sandbox_allow_read = []",
            "sandbox_allow_read = [] # Exact paths (after expanding ~) removed from deny-read, e.g. [\"~/.npmrc\"].",
        )
        .replace(
            "checks_network = \"allow\"",
            "checks_network = \"allow\" # allow | deny (checks only; macOS blocks all network, Linux ABI 4+ blocks TCP)",
        )
    }
}

/// Variáveis mínimas comuns para sessões em PTY:
/// - `HOME`, `PATH`: localização dos binários e credenciais locais (`~/.codex/auth.json`,
///   `~/.gemini/`); empiricamente em `PtySession`, `codex` e `agy` autenticam com ambos.
/// - `TERM`, `LANG`, `TMPDIR`: renderização TUI, locale UTF-8 e diretório temporário.
fn base_env_allow() -> Vec<String> {
    vec![
        "HOME".to_string(),
        "PATH".to_string(),
        "TERM".to_string(),
        "LANG".to_string(),
        "TMPDIR".to_string(),
    ]
}

/// Conjunto mínimo para Claude Code (e perfis genéricos):
/// além de `base_env_allow()`, `USER` é obrigatório — empiricamente em `PtySession`,
/// `claude` com `HOME`+`PATH` (ou mesmo com `LOGNAME`+`TERM`) exibe "Not logged in · run /login",
/// enquanto adicionar `USER` restaura a leitura do OAuth no Keychain do macOS.
fn claude_env_allow() -> Vec<String> {
    vec![
        "HOME".to_string(),
        "PATH".to_string(),
        "USER".to_string(),
        "TERM".to_string(),
        "LANG".to_string(),
        "TMPDIR".to_string(),
    ]
}

fn default_close_approved_after_minutes() -> u32 {
    15
}

/// Perfis autorizados para a mesma função, por ordem de preferência.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Route {
    pub standard: Vec<String>,
    pub complex: Vec<String>,
    pub pinned: Option<String>,
    pub disabled: bool,
}
impl Route {
    pub fn profiles(&self) -> impl Iterator<Item = &String> {
        self.standard
            .iter()
            .chain(&self.complex)
            .chain(&self.pinned)
    }
}

/// Seção `[run]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunConfig {
    pub max_concurrent: u32,
    pub budget_minutes: u32,
    /// Entrada sem cache mais saída. Ausência de limite preserva o modo legado.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, Route>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_budgets: BTreeMap<String, u64>,
    /// Minutos para encerrar um worker ocioso após a task ser aprovada (`0` desliga).
    #[serde(default = "default_close_approved_after_minutes")]
    pub close_approved_after_minutes: u32,
}

impl Default for RunConfig {
    fn default() -> Self {
        Self {
            max_concurrent: 2,
            budget_minutes: 180,
            token_budget: None,
            routes: BTreeMap::new(),
            agent_budgets: BTreeMap::new(),
            close_approved_after_minutes: default_close_approved_after_minutes(),
        }
    }
}

/// Seção `[guardrails]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GuardrailsConfig {
    pub max_rounds: u32,
    pub max_minutes: u32,
    pub max_total_minutes: u32,
    pub same_failure_threshold: u32,
    pub invalid_verdict_threshold: u32,
    pub max_causal_depth: u32,
    pub max_messages_per_minute: u32,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            max_rounds: 3,
            max_minutes: 45,
            max_total_minutes: 120,
            same_failure_threshold: 2,
            invalid_verdict_threshold: 3,
            max_causal_depth: 8,
            max_messages_per_minute: 20,
        }
    }
}

/// Modo de abertura de janelas para workers em `[ui]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenWorkersMode {
    #[default]
    None,
    Window,
}

/// Seção `[ui]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UiConfig {
    pub prefix_key: String,
    pub open_workers: OpenWorkersMode,
    pub status_line: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            prefix_key: "C-]".to_string(),
            open_workers: OpenWorkersMode::None,
            status_line: true,
        }
    }
}

/// Seção `[pause]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PauseConfig {
    pub grace_seconds: u32,
    pub keep_checkpoints: bool,
}

impl Default for PauseConfig {
    fn default() -> Self {
        Self {
            grace_seconds: 120,
            keep_checkpoints: false,
        }
    }
}

/// Seção `[daemon]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    pub idle_shutdown_minutes: u32,
    /// Grava a saída bruta do PTY em `<data_dir>/sessions/<id>/pty.raw.log` para diagnóstico.
    /// Só pode ser ligado na configuração global ou por `OCTRYX_RAW_PTY_LOG`.
    #[serde(default)]
    pub raw_pty_log: bool,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            idle_shutdown_minutes: 10,
            raw_pty_log: false,
        }
    }
}

/// Perfil individual em `[agents.<nome>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentProfile {
    pub command: String,
    pub adapter: String,
    /// Modelo com que o harness abre. Sem valor, vale o padrão do próprio harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Esforço de raciocínio (`low`, `medium`, `high`...). Os valores aceitos são os do harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub env_allow: Vec<String>,
    /// Raízes adicionais graváveis pelo sandbox do SO para este perfil.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_writable: Vec<String>,
}

/// Modo de execução de um papel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Oneshot,
    Interactive,
}

/// Seção `[roles]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RolesConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lead: Option<DefaultRoleConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker: Option<DefaultRoleConfig>,
    pub reviewer: ReviewerRoleConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultRoleConfig {
    pub profile: String,
}

/// Seção `[roles.reviewer]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReviewerRoleConfig {
    pub profile: String,
    pub mode: ExecutionMode,
    pub read_only: bool,
}

impl Default for ReviewerRoleConfig {
    fn default() -> Self {
        Self {
            profile: "claude".to_string(),
            mode: ExecutionMode::Oneshot,
            read_only: true,
        }
    }
}

/// Seção `[mcp]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct McpConfig {
    pub wait_for_events_timeout_seconds: u32,
    pub server_timeout_seconds: u32,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            wait_for_events_timeout_seconds: 45,
            server_timeout_seconds: 300,
        }
    }
}

/// Perfil de isolamento de processos.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxProfile {
    #[default]
    Standard,
    Strict,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SandboxConfig {
    pub strict: StrictConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StrictConfig {
    pub read: Vec<String>,
    pub write: Vec<String>,
    pub domains: Vec<String>,
}

/// Seção `[policy]` (D26, D27).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyConfig {
    pub sandbox_profile: SandboxProfile,
    pub isolate_caches: bool,
    /// Ausente permite acesso irrestrito. Uma lista vazia bloqueia toda a rede.
    pub network_domains: Option<Vec<String>>,
    /// Regex (sobre o comando ou alvo) que sempre bloqueiam.
    pub deny_patterns: Vec<String>,
    /// Regex que exigem aprovação humana.
    pub ask_patterns: Vec<String>,
    /// Pastas, além dos worktrees gerenciados, em que "confiar nesta pasta?" é aceito automaticamente.
    pub trusted_workdirs: Vec<String>,
    /// Máximo de respostas automáticas a modais por sessão (proteção contra laço).
    pub max_auto_responses: u32,
    /// Prazo, em segundos, para o humano decidir um pedido `ask`; depois vira negação.
    #[serde(default = "default_approval_timeout_seconds")]
    pub approval_timeout_seconds: u64,
    /// Análise estrutural de comandos destrutivos (aviso antecipado; o limite real é o sandbox do SO).
    #[serde(default = "default_destructive_guard")]
    pub destructive_guard: bool,
    /// Checkpoint do worktree (`refs/octryx/undo/...`) antes de comando permitido que apaga ou
    /// descarta algo no projeto. Depende da análise de `destructive_guard`.
    #[serde(default = "default_undo_checkpoints")]
    pub undo_checkpoints: bool,
    /// Negações seguidas que param a sessão (padrão 3; `0` desliga).
    #[serde(default = "default_max_consecutive_denials")]
    pub max_consecutive_denials: u32,
    /// Negações no total, na sessão, que a param (padrão 20; `0` desliga).
    #[serde(default = "default_max_session_denials")]
    pub max_session_denials: u32,
    /// Sandbox do Codex quando ele é o **lead** (o Codex não tem hook de pré-execução, então o
    /// sandbox nativo é a única proteção). O worker Codex sempre usa `workspace-write`.
    #[serde(default)]
    pub codex_lead_sandbox: CodexSandboxMode,
    /// Modo do sandbox de SO aplicado ao lead (padrão: `os`).
    #[serde(default)]
    pub lead_sandbox: LeadSandboxMode,
    /// Raízes adicionais graváveis pelo lead dentro do sandbox de SO (expande `~`).
    #[serde(default)]
    pub lead_writable: Vec<String>,
    /// Modo do sandbox de SO aplicado aos workers.
    pub worker_sandbox: WorkerSandboxMode,
    /// Caminhos que o worker não pode ler dentro do sandbox de SO.
    pub sandbox_deny_read: Vec<String>,
    /// Caminhos exatos removidos da lista de leituras negadas, após expandir `~`.
    #[serde(default)]
    pub sandbox_allow_read: Vec<String>,
    /// Rede permitida aos checks da task (`allow` ou `deny`). Nunca afeta worker nem revisor.
    #[serde(default)]
    pub checks_network: ChecksNetworkMode,
}

/// Rede permitida aos checks da task (`[policy] checks_network`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksNetworkMode {
    /// Mantém a rede liberada para os checks (padrão).
    #[default]
    Allow,
    /// Bloqueia a rede para os checks (total no macOS; TCP bind/connect no Linux ABI 4+).
    Deny,
}

/// Modo do sandbox de SO aplicado ao lead (`[policy] lead_sandbox`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeadSandboxMode {
    /// Exige o sandbox de SO disponível para o lead (padrão).
    #[default]
    Os,
    /// Desativa o sandbox de SO para o lead.
    None,
}

/// Modo do sandbox de SO aplicado aos workers (`[policy] worker_sandbox`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerSandboxMode {
    /// Ativa o sandbox de SO e recusa abrir quando estiver indisponível.
    #[default]
    Auto,
    /// Exige o sandbox de SO disponível.
    Os,
    /// Desativa o sandbox de SO.
    None,
}

/// Modo de sandbox aplicado ao lead Codex (`[policy] codex_lead_sandbox`, M1 da EXEC-010).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexSandboxMode {
    /// `-s workspace-write`, com o diretório git como raiz gravável (padrão).
    #[default]
    WorkspaceWrite,
    /// `-s read-only`.
    ReadOnly,
    /// Nenhuma flag de sandbox: vale o que estiver no `~/.codex/config.toml` do usuário.
    None,
}

impl CodexSandboxMode {
    /// Valor passado ao `-s` do Codex; `None` quando o Octryx não acrescenta a flag.
    #[must_use]
    pub fn codex_flag(self) -> Option<&'static str> {
        match self {
            Self::WorkspaceWrite => Some("workspace-write"),
            Self::ReadOnly => Some("read-only"),
            Self::None => Option::None,
        }
    }
}

/// Caminhos padrão (relativos ao `HOME`) que o sandbox impede de ler.
pub const DEFAULT_SANDBOX_DENY_READ: &[&str] = &[
    ".ssh",
    ".aws",
    ".gnupg",
    ".netrc",
    ".config/gh",
    ".kube",
    ".docker/config.json",
    ".npmrc",
    ".git-credentials",
    ".cargo/credentials.toml",
];

/// Prazo padrão em segundos para uma decisão humana sobre uma ferramenta.
pub const DEFAULT_APPROVAL_TIMEOUT_SECS: u64 = 300;

fn default_approval_timeout_seconds() -> u64 {
    DEFAULT_APPROVAL_TIMEOUT_SECS
}

fn default_destructive_guard() -> bool {
    true
}

fn default_undo_checkpoints() -> bool {
    true
}

fn default_max_consecutive_denials() -> u32 {
    3
}

fn default_max_session_denials() -> u32 {
    20
}

impl Default for PolicyConfig {
    fn default() -> Self {
        let v = |xs: &[&str]| xs.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        Self {
            sandbox_profile: SandboxProfile::Standard,
            isolate_caches: false,
            network_domains: None,
            deny_patterns: v(&[
                r"\bgit\b[^|;&\n]*\spush\b",
                r"\bgit\s+reset\s+--hard\b",
                r"\bgit\s+clean\s+-[a-zA-Z]*f",
                r"\bgit\s+(rebase|filter-branch|filter-repo)\b",
                r"\brm\s+-[a-zA-Z]*[rR][a-zA-Z]*\s+(/|~|\$HOME|/Users/[^/\s]+|/home/[^/\s]+)/?\*?(\s|$)",
                r"\bsudo\b",
                r"(~|\$HOME|/Users/[^/\s]+)/\.(claude|codex|gemini|cursor|config|cargo)(/|\s|$)",
            ]),
            ask_patterns: v(&[
                r"\bgit\s+branch\s+-[dD]\b",
                r"\bgit\s+checkout\s+(main|master)\b",
                r"\bcurl\b[^|]*\|\s*(ba)?sh\b",
            ]),
            trusted_workdirs: Vec::new(),
            max_auto_responses: 5,
            approval_timeout_seconds: default_approval_timeout_seconds(),
            destructive_guard: default_destructive_guard(),
            undo_checkpoints: default_undo_checkpoints(),
            max_consecutive_denials: default_max_consecutive_denials(),
            max_session_denials: default_max_session_denials(),
            codex_lead_sandbox: CodexSandboxMode::default(),
            lead_sandbox: LeadSandboxMode::default(),
            lead_writable: Vec::new(),
            worker_sandbox: WorkerSandboxMode::default(),
            sandbox_deny_read: DEFAULT_SANDBOX_DENY_READ
                .iter()
                .map(|path| format!("~/{path}"))
                .collect(),
            sandbox_allow_read: Vec::new(),
            checks_network: ChecksNetworkMode::default(),
        }
    }
}

fn subset(items: &[String], allowed: &[String]) -> bool {
    items.iter().all(|item| allowed.contains(item))
}

fn check_global_security(
    explicit: &toml::Table,
    baseline: &OctryxConfig,
    effective: &OctryxConfig,
) -> Result<(), String> {
    let conflict = |field: &str| {
        format!(
            "octryx.toml cannot weaken global {field}. Review the global policy before changing project permissions."
        )
    };
    let g = &baseline.policy;
    let p = &effective.policy;
    let has = |field: &str| explicit.get("policy").and_then(|v| v.get(field)).is_some();
    let sandbox_rules = has("sandbox_deny_read") || g.network_domains.is_some() || g.isolate_caches;
    let codex_level = |mode| match mode {
        CodexSandboxMode::None => 0,
        CodexSandboxMode::WorkspaceWrite => 1,
        CodexSandboxMode::ReadOnly => 2,
    };
    let disabled_or_higher = |old, new| old != 0 && (new == 0 || new > old);
    for (key, weaker) in [
        (
            "sandbox_profile",
            g.sandbox_profile == SandboxProfile::Strict
                && p.sandbox_profile != SandboxProfile::Strict,
        ),
        ("isolate_caches", g.isolate_caches && !p.isolate_caches),
        (
            "lead_sandbox",
            g.lead_sandbox != LeadSandboxMode::None && p.lead_sandbox == LeadSandboxMode::None,
        ),
        (
            "worker_sandbox",
            g.worker_sandbox != WorkerSandboxMode::None
                && p.worker_sandbox == WorkerSandboxMode::None,
        ),
        (
            "codex_lead_sandbox",
            codex_level(p.codex_lead_sandbox) < codex_level(g.codex_lead_sandbox),
        ),
        (
            "checks_network",
            g.checks_network == ChecksNetworkMode::Deny
                && p.checks_network != ChecksNetworkMode::Deny,
        ),
        (
            "destructive_guard",
            g.destructive_guard && !p.destructive_guard,
        ),
        (
            "undo_checkpoints",
            g.undo_checkpoints && !p.undo_checkpoints,
        ),
        (
            "max_auto_responses",
            p.max_auto_responses > g.max_auto_responses,
        ),
        (
            "approval_timeout_seconds",
            p.approval_timeout_seconds > g.approval_timeout_seconds,
        ),
        (
            "max_consecutive_denials",
            disabled_or_higher(g.max_consecutive_denials, p.max_consecutive_denials),
        ),
        (
            "max_session_denials",
            disabled_or_higher(g.max_session_denials, p.max_session_denials),
        ),
        ("deny_patterns", !subset(&g.deny_patterns, &p.deny_patterns)),
        ("ask_patterns", !subset(&g.ask_patterns, &p.ask_patterns)),
        (
            "trusted_workdirs",
            !subset(&p.trusted_workdirs, &g.trusted_workdirs),
        ),
        ("lead_writable", !subset(&p.lead_writable, &g.lead_writable)),
        (
            "sandbox_deny_read",
            !subset(&g.sandbox_deny_read, &p.sandbox_deny_read),
        ),
        (
            "sandbox_allow_read",
            !subset(&p.sandbox_allow_read, &g.sandbox_allow_read),
        ),
        (
            "network_domains",
            !subset(
                p.network_domains.as_deref().unwrap_or_default(),
                g.network_domains.as_deref().unwrap_or_default(),
            ),
        ),
    ] {
        if weaker
            && (has(key)
                || (key == "sandbox_allow_read" && has("sandbox_deny_read"))
                || (sandbox_rules && matches!(key, "lead_sandbox" | "worker_sandbox")))
        {
            return Err(conflict(&format!("policy.{key}")));
        }
    }
    if !baseline.daemon.raw_pty_log && effective.daemon.raw_pty_log {
        return Err(
            "octryx.toml cannot enable daemon.raw_pty_log. Set [daemon] raw_pty_log = true in the global config or OCTRYX_RAW_PTY_LOG=1 for diagnostics."
                .to_string(),
        );
    }
    let global = &baseline.sandbox.strict;
    let project = &effective.sandbox.strict;
    for (key, before, after) in [
        ("read", &global.read, &project.read),
        ("write", &global.write, &project.write),
        ("domains", &global.domains, &project.domains),
    ] {
        if explicit
            .get("sandbox")
            .and_then(|v| v.get("strict"))
            .and_then(|v| v.get(key))
            .is_some()
            && !subset(after, before)
        {
            return Err(conflict(&format!("sandbox.strict.{key}")));
        }
    }
    for (name, profile) in &baseline.agents {
        if explicit
            .get("agents")
            .and_then(|v| v.get(name))
            .and_then(|v| v.get("sandbox_writable"))
            .is_some()
            && !subset(
                &effective.agents[name].sandbox_writable,
                &profile.sandbox_writable,
            )
        {
            return Err(conflict(&format!("agents.{name}.sandbox_writable")));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(global: &str, project: &str) -> Result<(OctryxConfig, ConfigSources), String> {
        let home = std::env::temp_dir().join(ulid::Ulid::generate().to_string());
        OctryxConfig::preview(&home.join("project"), &home, Some(global), Some(project))
    }

    #[test]
    fn layers_attribute_values_and_preview_without_writing() {
        let home = std::env::temp_dir().join(ulid::Ulid::generate().to_string());
        let workdir = home.join("project");
        let path = OctryxConfig::global_path(&home);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(&workdir).unwrap();
        assert_eq!(
            OctryxConfig::load_project_in(&workdir, &home).unwrap(),
            OctryxConfig::default()
        );
        std::fs::write(
            &path,
            "[run]\nmax_concurrent=6\nbudget_minutes=60\n[agents.codex]\nmodel='global'",
        )
        .unwrap();
        std::fs::write(
            workdir.join("octryx.toml"),
            "[run]\nbudget_minutes=30\n[agents.codex]\neffort='high'",
        )
        .unwrap();
        let (cfg, origin) = OctryxConfig::load_with_sources(&workdir, &home).unwrap();
        assert_eq!(cfg.run.max_concurrent, 6);
        assert_eq!(cfg.run.budget_minutes, 30);
        assert_eq!(cfg.agents["codex"].model.as_deref(), Some("global"));
        assert_eq!(origin["run.max_concurrent"], "global");
        assert_eq!(origin["run.budget_minutes"], "project");
        assert_eq!(origin["agents.codex.effort"], "project");
        assert_eq!(origin["agents.codex.command"], "default");
        let (proposed, _) = OctryxConfig::preview(&workdir, &home, None, Some("")).unwrap();
        assert_eq!(proposed.run.budget_minutes, 60);
        assert_eq!(OctryxConfig::load_project_in(&workdir, &home).unwrap(), cfg);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn project_only_keeps_legacy_agent_map_and_absent_network_policy() {
        let raw = "[agents.custom]\ncommand='tool'\nadapter='pty-generic'";
        let cfg = preview("", raw).unwrap().0;
        assert_eq!(cfg, OctryxConfig::from_toml_str(raw).unwrap());
        assert_eq!(cfg.agents.len(), 1);
        assert_eq!(cfg.policy.network_domains, None);
    }

    #[test]
    fn project_may_narrow_explicit_global_permissions() {
        let global = "[policy]\nnetwork_domains=['example.org']\ndeny_patterns=['one']\nmax_session_denials=4";
        let project =
            "[policy]\nnetwork_domains=[]\ndeny_patterns=['one','two']\nmax_session_denials=1";
        let (cfg, _) = preview(global, project).unwrap();
        assert_eq!(cfg.policy.network_domains, Some(vec![]));
        assert_eq!(cfg.policy.deny_patterns, ["one", "two"]);
        assert_eq!(
            OctryxConfig::from_toml_str(&cfg.to_toml_string().unwrap()).unwrap(),
            cfg
        );
    }

    #[test]
    fn explicit_global_security_cannot_be_relaxed() {
        for (global, project) in [
            (
                "policy.checks_network='deny'",
                "policy.checks_network='allow'",
            ),
            ("policy.worker_sandbox='os'", "policy.worker_sandbox='none'"),
            (
                "policy.codex_lead_sandbox='read-only'",
                "policy.codex_lead_sandbox='workspace-write'",
            ),
            (
                "policy.max_session_denials=2",
                "policy.max_session_denials=0",
            ),
            (
                "policy.undo_checkpoints=true",
                "policy.undo_checkpoints=false",
            ),
            ("policy.isolate_caches=true", "policy.isolate_caches=false"),
            ("policy.deny_patterns=['one']", "policy.deny_patterns=[]"),
            (
                "policy.sandbox_deny_read=['~/secret']",
                "policy.sandbox_allow_read=['~/secret']",
            ),
            (
                "policy.network_domains=[]",
                "policy.network_domains=['example.org']",
            ),
            ("policy.network_domains=[]", "policy.lead_sandbox='none'"),
            (
                "agents.codex.sandbox_writable=[]",
                "agents.codex.sandbox_writable=['/']",
            ),
        ] {
            let err = preview(global, project).unwrap_err();
            assert!(err.contains("cannot weaken"), "{global} / {project}: {err}");
        }
        assert!(preview("policy.worker_sandbox='typo'", "policy.worker_sandbox='os'").is_err());
    }

    #[test]
    fn strict_is_explicit_and_fails_closed() {
        let incomplete = "policy.sandbox_profile='strict'";
        let complete = format!("{incomplete}\n[sandbox.strict]\nread=[]\nwrite=[]\ndomains=[]");
        for raw in [
            incomplete,
            &format!("{incomplete}\n[sandbox.strict]\nread=[]\nwrite=[]"),
        ] {
            let err = OctryxConfig::from_toml_str(raw).unwrap_err();
            assert!(err.to_string().contains("octryx sandbox setup"));
        }
        let wider = complete.replace("domains=[]", "domains=['example.org']");
        assert!(preview("policy.network_domains=[]", &wider).is_err());
        assert!(
            preview(
                &complete,
                "policy.sandbox_profile='standard'\npolicy.network_domains=['example.org']"
            )
            .is_err()
        );
        let cfg = preview(&complete, "").unwrap().0;
        assert_eq!(cfg.policy.sandbox_profile, SandboxProfile::Strict);
        assert_eq!(
            OctryxConfig::from_toml_str(&cfg.to_toml_string().unwrap()).unwrap(),
            cfg
        );
        assert!(preview(&complete, "policy.sandbox_profile='standard'").is_err());
        assert!(preview(&complete, "sandbox.strict.write=['/']").is_err());
        assert!(preview(&complete, "policy.worker_sandbox='none'").is_err());
    }

    #[test]
    fn default_roles_are_optional_and_round_trip() {
        let default = OctryxConfig::default();
        assert!(default.roles.worker.is_none() && default.roles.lead.is_none());
        let cfg = OctryxConfig::from_toml_str(
            "[roles.lead]\nprofile = 'codex'\n[roles.worker]\nprofile = 'kiro'",
        )
        .unwrap();
        assert_eq!(cfg.roles.lead.as_ref().unwrap().profile, "codex");
        assert_eq!(cfg.roles.worker.as_ref().unwrap().profile, "kiro");
        assert_eq!(cfg.roles.reviewer, default.roles.reviewer);
        assert_eq!(
            OctryxConfig::from_toml_str(&cfg.to_toml_string().unwrap()).unwrap(),
            cfg
        );
        assert!(OctryxConfig::from_toml_str("[roles.worker]\nname = 'abc'").is_err());
    }

    #[test]
    fn codex_lead_sandbox_defaults_to_workspace_write_when_absent() {
        let cfg = OctryxConfig::from_toml_str("[policy]\napproval_timeout_seconds = 30\n").unwrap();
        assert_eq!(
            cfg.policy.codex_lead_sandbox,
            CodexSandboxMode::WorkspaceWrite
        );
        assert!(cfg.policy.destructive_guard);
        assert!(cfg.policy.undo_checkpoints);
        assert_eq!(cfg.policy.max_consecutive_denials, 3);
        assert_eq!(cfg.policy.max_session_denials, 20);
        let cfg = OctryxConfig::from_toml_str(
            "[policy]\nmax_consecutive_denials = 0\nmax_session_denials = 7\n",
        )
        .unwrap();
        assert_eq!(cfg.policy.max_consecutive_denials, 0);
        assert_eq!(cfg.policy.max_session_denials, 7);
        let cfg = OctryxConfig::from_toml_str("[policy]\nundo_checkpoints = false\n").unwrap();
        assert!(!cfg.policy.undo_checkpoints);
        let cfg = OctryxConfig::from_toml_str("").unwrap();
        assert_eq!(
            cfg.policy.codex_lead_sandbox,
            CodexSandboxMode::WorkspaceWrite
        );
        assert!(cfg.policy.destructive_guard);
        let def = PolicyConfig::default();
        assert!(def.destructive_guard);
        assert!(
            !def.ask_patterns.iter().any(|p| p.contains(r"\brm\s+")),
            "ask padrão não deve conter regex genérica de rm -r: {:?}",
            def.ask_patterns
        );
        assert!(
            def.deny_patterns.iter().any(|p| p.contains(r"\brm\s+")),
            "deny padrão deve manter regex de rm: {:?}",
            def.deny_patterns
        );
    }

    #[test]
    fn codex_lead_sandbox_parses_each_value_and_rejects_invalid() {
        for (raw, mode) in [
            ("workspace-write", CodexSandboxMode::WorkspaceWrite),
            ("read-only", CodexSandboxMode::ReadOnly),
            ("none", CodexSandboxMode::None),
        ] {
            let cfg =
                OctryxConfig::from_toml_str(&format!("[policy]\ncodex_lead_sandbox = \"{raw}\"\n"))
                    .unwrap();
            assert_eq!(cfg.policy.codex_lead_sandbox, mode);
        }
        let err = OctryxConfig::from_toml_str("[policy]\ncodex_lead_sandbox = \"full\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("codex_lead_sandbox") || err.contains("unknown variant"),
            "{err}"
        );
        assert!(
            err.contains("workspace-write"),
            "o erro deve listar os valores válidos: {err}"
        );
    }

    #[test]
    fn init_template_comments_the_codex_lead_sandbox_default() {
        let template = OctryxConfig::default_template_toml();
        assert!(!template.contains("\n[sandbox.strict]"));
        assert!(template.contains("# codex_lead_sandbox = \"workspace-write\""));
        assert!(template.contains("# or \"read-only\" or \"none\""));
        assert!(!template.contains("\ncodex_lead_sandbox"));
        let parsed = OctryxConfig::from_toml_str(&template).unwrap();
        assert_eq!(
            parsed.policy.codex_lead_sandbox,
            CodexSandboxMode::WorkspaceWrite
        );
        assert_eq!(parsed.agents["cursor"].sandbox_writable, ["~/.cursor"]);
        assert!(template.contains("sandbox_writable = [\"~/.cursor\"] # Add the real agent state directory here if it differs."));
        assert!(template.contains("sandbox_allow_read = [] # Exact paths (after expanding ~) removed from deny-read, e.g. [\"~/.npmrc\"]."));
        assert!(parsed.policy.sandbox_allow_read.is_empty());
        assert!(template.contains("checks_network = \"allow\" # allow | deny (checks only; macOS blocks all network, Linux ABI 4+ blocks TCP)"));
        assert_eq!(parsed.policy.checks_network, ChecksNetworkMode::Allow);
    }

    #[test]
    fn checks_network_defaults_parses_values_and_rejects_invalid() {
        let defaults = OctryxConfig::default();
        assert_eq!(defaults.policy.checks_network, ChecksNetworkMode::Allow);
        let absent = OctryxConfig::from_toml_str("[policy]\n").unwrap();
        assert_eq!(absent.policy.checks_network, ChecksNetworkMode::Allow);
        for (value, expected) in [
            ("allow", ChecksNetworkMode::Allow),
            ("deny", ChecksNetworkMode::Deny),
        ] {
            let parsed =
                OctryxConfig::from_toml_str(&format!("[policy]\nchecks_network = \"{value}\"\n"))
                    .unwrap();
            assert_eq!(parsed.policy.checks_network, expected);
        }
        let error = OctryxConfig::from_toml_str("[policy]\nchecks_network = \"offline\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("checks_network") || error.contains("unknown variant"),
            "{error}"
        );
        assert!(
            error.contains("allow") && error.contains("deny"),
            "o erro deve listar os valores válidos: {error}"
        );
    }

    #[test]
    fn worker_sandbox_config_defaults_parses_values_and_rejects_invalid_values() {
        let defaults = OctryxConfig::default();
        assert_eq!(defaults.policy.worker_sandbox, WorkerSandboxMode::Auto);
        assert_eq!(
            defaults.policy.sandbox_deny_read,
            [
                "~/.ssh",
                "~/.aws",
                "~/.gnupg",
                "~/.netrc",
                "~/.config/gh",
                "~/.kube",
                "~/.docker/config.json",
                "~/.npmrc",
                "~/.git-credentials",
                "~/.cargo/credentials.toml",
            ]
        );
        assert!(defaults.policy.sandbox_allow_read.is_empty());
        let parsed_allow = OctryxConfig::from_toml_str(
            "[policy]\nsandbox_allow_read = [\"~/.npmrc\", \"~/.config/gh\"]\n",
        )
        .unwrap();
        assert_eq!(
            parsed_allow.policy.sandbox_allow_read,
            ["~/.npmrc", "~/.config/gh"]
        );
        assert!(
            OctryxConfig::from_toml_str("[policy]\nsandbox_allow_read = \"~/.npmrc\"\n").is_err()
        );
        for (value, expected) in [
            ("auto", WorkerSandboxMode::Auto),
            ("os", WorkerSandboxMode::Os),
            ("none", WorkerSandboxMode::None),
        ] {
            let parsed =
                OctryxConfig::from_toml_str(&format!("[policy]\nworker_sandbox = \"{value}\"\n"))
                    .unwrap();
            assert_eq!(parsed.policy.worker_sandbox, expected);
        }
        let error = OctryxConfig::from_toml_str("[policy]\nworker_sandbox = \"full\"\n")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("worker_sandbox") || error.contains("unknown variant"),
            "{error}"
        );

        let parsed = OctryxConfig::from_toml_str("[agents.cursor]\ncommand = \"agent\"\nadapter = \"pty-generic\"\nsandbox_writable = [\"~/.grok\"]\n").unwrap();
        assert_eq!(parsed.agents["cursor"].sandbox_writable, ["~/.grok"]);
        assert!(OctryxConfig::from_toml_str("[agents.cursor]\ncommand = \"agent\"\nadapter = \"pty-generic\"\nsandbox_writable = \"~/.grok\"\n").is_err());

        assert_eq!(defaults.policy.lead_sandbox, LeadSandboxMode::Os);
        assert!(defaults.policy.lead_writable.is_empty());
        for (value, expected) in [("os", LeadSandboxMode::Os), ("none", LeadSandboxMode::None)] {
            let parsed =
                OctryxConfig::from_toml_str(&format!("[policy]\nlead_sandbox = \"{value}\"\n"))
                    .unwrap();
            assert_eq!(parsed.policy.lead_sandbox, expected);
        }
        assert!(OctryxConfig::from_toml_str("[policy]\nlead_sandbox = \"auto\"\n").is_err());
        let parsed_lw =
            OctryxConfig::from_toml_str("[policy]\nlead_writable = [\"~/extra\"]\n").unwrap();
        assert_eq!(parsed_lw.policy.lead_writable, ["~/extra"]);
        assert!(OctryxConfig::from_toml_str("[policy]\nlead_writable = \"~/extra\"\n").is_err());

        let template = OctryxConfig::default_template_toml();
        assert!(template.contains("lead_sandbox = \"os\" #"));
        assert!(template.contains("lead_writable = [] #"));
        let parsed_template = OctryxConfig::from_toml_str(&template).unwrap();
        assert_eq!(parsed_template.policy.lead_sandbox, LeadSandboxMode::Os);
        assert!(parsed_template.policy.lead_writable.is_empty());
    }

    #[test]
    fn default_profiles_include_empirical_auth_and_pty_env_allow() {
        let cfg = OctryxConfig::default();

        let claude = &cfg.agents["claude"].env_allow;
        for var in ["HOME", "PATH", "USER", "TERM", "LANG", "TMPDIR"] {
            assert!(
                claude.iter().any(|v| v == var),
                "perfil claude deve permitir {var}"
            );
        }

        for name in ["codex", "agy"] {
            let allow = &cfg.agents[name].env_allow;
            for var in ["HOME", "PATH", "TERM", "LANG", "TMPDIR"] {
                assert!(
                    allow.iter().any(|v| v == var),
                    "perfil {name} deve permitir {var}"
                );
            }
        }

        let cursor = &cfg.agents["cursor"].env_allow;
        for var in ["HOME", "PATH", "USER", "TERM", "LANG", "TMPDIR"] {
            assert!(
                cursor.iter().any(|v| v == var),
                "perfil cursor deve permitir {var}"
            );
        }
    }
}

/// Seção `[notify]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NotifyConfig {
    /// Comando (argv) executado para notificar; `{title}` e `{message}` são substituídos.
    /// Vazio desliga as notificações.
    pub command: Vec<String>,
    /// Eventos que notificam (`escalated`, `blocked`, `approved`, `hook_failure`,
    /// `needs_attention`, `reviewer_unavailable`, `approval.requested`).
    pub on: Vec<String>,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            command: vec![
                "osascript".to_string(),
                "-e".to_string(),
                "display notification \"{message}\" with title \"{title}\"".to_string(),
            ],
            on: vec![
                "escalated".to_string(),
                "blocked".to_string(),
                "approved".to_string(),
                "hook_failure".to_string(),
                "needs_attention".to_string(),
                "reviewer_unavailable".to_string(),
                "approval.requested".to_string(),
            ],
        }
    }
}

/// Seção `[checks]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ChecksConfig {
    /// Timeout de cada comando de check, em segundos.
    pub timeout_seconds: u32,
    /// Roda a varredura de segredos e dados pessoais (D19) nos arquivos alterados.
    pub sensitive_scan: bool,
    /// Linhas finais da saída guardadas por comando.
    pub output_tail_lines: u32,
}

impl Default for ChecksConfig {
    fn default() -> Self {
        Self {
            timeout_seconds: 300,
            sensitive_scan: true,
            output_tail_lines: 40,
        }
    }
}

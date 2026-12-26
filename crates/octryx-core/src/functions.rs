//! Permissões declarativas de uma execução. A configuração global é o teto
//! para funções que delegam trabalho ou podem agir em serviços externos.
use crate::{OctryxConfig, api::tools};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowConfig {
    pub lead: String,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default = "deny")]
    pub default: String,
}

fn deny() -> String {
    "deny".into()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionConfig {
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
    #[serde(default)]
    pub read: Vec<String>,
    #[serde(default)]
    pub write: Vec<String>,
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub branches: Vec<String>,
    #[serde(default)]
    pub delegate: Vec<String>,
    #[serde(default)]
    pub require: Vec<String>,
    /// Comandos de checks e deploy definidos pelo humano na camada global.
    #[serde(default)]
    pub commands: BTreeMap<String, Vec<String>>,
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub(crate) fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('~')
        && !path.chars().any(char::is_control)
        && !path.contains(['\\', ':', '*', '?', '[', ']', '{', '}'])
        && path.split('/').all(|part| {
            let lower = part.to_ascii_lowercase();
            !matches!(
                lower.as_str(),
                "" | "."
                    | ".."
                    | ".git"
                    | ".octryx"
                    | ".ssh"
                    | ".aws"
                    | ".codex"
                    | ".claude"
                    | ".env"
                    | ".netrc"
                    | ".npmrc"
            ) && !lower.starts_with(".env.")
        })
}

fn valid_branch(value: &str) -> bool {
    let base = value.strip_suffix("/*").unwrap_or(value);
    !base.starts_with('-')
        && !base.contains("..")
        && base.split('/').all(|p| {
            !p.is_empty() && !p.starts_with('.') && !p.ends_with('.') && !p.ends_with(".lock")
        })
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

fn subset(requested: &[String], ceiling: &[String]) -> bool {
    requested.iter().all(|v| ceiling.contains(v))
}

fn distinct(items: &[String]) -> bool {
    items.iter().collect::<BTreeSet<_>>().len() == items.len()
}

const FLOW_ACTIONS: &[&str] = &[
    "git.status",
    "git.log",
    "git.diff",
    "git.commit",
    "patch.submit",
    "patch.apply",
    "checks.run",
    "deploy.staging",
    "deploy.production",
    "artifact.verify",
];

impl FunctionConfig {
    /// Papel normalizado durante o carregamento da configuração.
    #[must_use]
    pub fn kind(&self) -> &str {
        self.role.as_deref().unwrap_or("worker")
    }

    /// Autorização exata. Ações em `ask` só podem prosseguir com decisão humana.
    #[must_use]
    pub fn permits(&self, action: &str) -> bool {
        self.allow.iter().chain(&self.ask).any(|a| a == action)
    }

    /// Filtro para o catálogo MCP. Ações multiplexadas exigem nova verificação
    /// de `permits` no daemon antes de qualquer efeito.
    #[must_use]
    pub fn allows(&self, tool: &str) -> bool {
        use tools::*;
        if self.kind() == "reviewer" {
            return false;
        }
        let message = self.permits("message");
        match tool {
            HANDOFF_DONE => true,
            GITHUB => self
                .allow
                .iter()
                .chain(&self.ask)
                .any(|a| a.starts_with("github.")),
            "flow" => FLOW_ACTIONS.iter().any(|a| self.permits(a)),
            SEND | ASK | REPLY | READ_INBOX | ACK | WAIT_FOR_EVENTS => {
                message || self.permits(tool)
            }
            REPORT_PROGRESS => {
                self.kind() != "lead"
                    && (message || self.permits(tool) || self.permits("checks.report"))
            }
            CREATE_TASK => self.permits(tool) || self.permits("task.create"),
            UPDATE_TASK_BASE => self.permits(tool) || self.permits("task.update_base"),
            SPAWN_AGENT => self.permits(tool) || self.permits("agent.delegate"),
            READ_REVIEW => self.permits(tool) || self.permits("review.summary"),
            GET_PLAYBOOK => self.permits(tool) || self.permits("playbook.read"),
            PAUSE_RUN => self.permits(tool) || self.permits("run.pause"),
            END_RUN => self.permits(tool) || self.permits("run.end"),
            SUBMIT => {
                self.permits(tool) || self.permits("task.submit") || self.permits("git.commit")
            }
            STATUS => self.permits(tool),
            _ => false,
        }
    }

    /// Aceita nomes exatos ou prefixos de branch terminados por uma barra e asterisco.
    #[must_use]
    pub fn allows_branch(&self, branch: &str) -> bool {
        valid_branch(branch)
            && !branch.contains('*')
            && self.branches.iter().any(|rule| {
                rule == branch
                    || rule.strip_suffix("/*").is_some_and(|prefix| {
                        branch
                            .strip_prefix(prefix)
                            .is_some_and(|s| s.starts_with('/'))
                    })
            })
    }

    fn validate(&self, name: &str) -> Result<(), String> {
        let kind = self.kind();
        if !matches!(
            kind,
            "lead" | "worker" | "implementation" | "qa" | "reviewer" | "gitflow" | "release"
        ) {
            return Err(format!("functions.{name}.role is unknown"));
        }
        let bad = |field: &str| format!("invalid functions.{name}.{field}");
        for (field, items) in [
            ("allow", &self.allow),
            ("ask", &self.ask),
            ("read", &self.read),
            ("write", &self.write),
            ("checks", &self.checks),
            ("branches", &self.branches),
            ("delegate", &self.delegate),
            ("require", &self.require),
        ] {
            if !distinct(items) {
                return Err(bad(field));
            }
        }
        for action in &self.allow {
            use tools::*;
            let ok = match action.as_str() {
                "message" | SEND | ASK | REPLY | READ_INBOX | ACK | WAIT_FOR_EVENTS
                | HANDOFF_DONE | STATUS => kind != "reviewer",
                "task.create" | CREATE_TASK | "task.update_base" | UPDATE_TASK_BASE
                | "review.summary" | READ_REVIEW | "playbook.read" | GET_PLAYBOOK | "run.pause"
                | PAUSE_RUN | "run.end" | END_RUN => kind == "lead",
                "agent.delegate" | SPAWN_AGENT => kind == "lead",
                "checks.report" | REPORT_PROGRESS => !matches!(kind, "lead" | "reviewer"),
                "task.submit" | SUBMIT | "patch.submit" => {
                    matches!(kind, "implementation" | "worker")
                }
                "contract.write" => matches!(kind, "implementation" | "worker" | "gitflow"),
                "project.read" => kind != "reviewer",
                "snapshot.read" | "review.submit" => kind == "reviewer",
                "diff.read" => matches!(kind, "reviewer" | "gitflow"),
                "git.status" | "git.log" | "git.diff" | "git.commit" | "patch.apply" => {
                    kind == "gitflow"
                }
                "checks.run" => matches!(kind, "implementation" | "worker" | "qa"),
                "github.prs" | "github.issues" | "github.ci" | "github.watch" | "github.logs" => {
                    matches!(kind, "gitflow" | "release" | "lead" | "qa")
                }
                "artifact.verify" => matches!(kind, "release" | "qa"),
                _ => false,
            };
            if !ok {
                return Err(bad("allow"));
            }
        }
        for action in &self.ask {
            let ok = match action.as_str() {
                "github.push" | "github.create_pr" => kind == "gitflow",
                "github.merge" | "github.tag" | "github.release" | "deploy.staging"
                | "deploy.production" => kind == "release",
                _ => false,
            };
            if !ok {
                return Err(bad("ask"));
            }
        }
        if self.read.iter().chain(&self.write).any(|p| !valid_path(p)) {
            return Err(bad("read/write (expected project-relative paths)"));
        }
        if !self.read.is_empty() && !(self.permits("snapshot.read") || self.permits("project.read"))
        {
            return Err(bad("read requires snapshot.read or project.read"));
        }
        if !self.write.is_empty()
            && !(self.permits("contract.write") || self.permits("patch.apply"))
        {
            return Err(bad("write requires contract.write or patch.apply"));
        }
        if self.branches.iter().any(|b| !valid_branch(b))
            || (self.branches.is_empty()
                && ["git.commit", "github.push", "github.create_pr"]
                    .iter()
                    .any(|a| self.permits(a)))
        {
            return Err(bad(
                "branches (expected exact names or prefixes ending in /*)",
            ));
        }
        if self.checks.iter().any(|key| !identifier(key))
            || (self.permits("checks.run") && self.checks.is_empty())
        {
            return Err(bad("checks"));
        }
        for command in self
            .checks
            .iter()
            .chain(self.ask.iter().filter(|a| a.starts_with("deploy.")))
        {
            if !self.commands.contains_key(command) {
                return Err(bad("commands (missing registered argv)"));
            }
        }
        for (key, argv) in &self.commands {
            if !(identifier(key) || matches!(key.as_str(), "deploy.staging" | "deploy.production"))
                || !argv
                    .first()
                    .is_some_and(|file| std::path::Path::new(file).is_absolute())
                || argv.iter().any(|arg| arg.contains('\0'))
            {
                return Err(bad("commands (expected absolute executable and argv)"));
            }
        }
        if self.require.iter().any(|rule| {
            !matches!(
                rule.as_str(),
                "checks.passed" | "review.approved" | "ci.success" | "same_sha"
            )
        }) {
            return Err(bad("require"));
        }
        if self.require.iter().any(|rule| rule == "ci.success") && !self.permits("github.ci") {
            return Err(bad("ci.success requires github.ci"));
        }
        if !self.delegate.is_empty() && !self.allows(tools::SPAWN_AGENT) {
            return Err(bad("delegate requires agent.delegate"));
        }
        Ok(())
    }

    fn needs_human_policy(&self) -> bool {
        !self.delegate.is_empty()
            || !self.commands.is_empty()
            || !self.ask.is_empty()
            || self.allow.iter().any(|a| {
                a.starts_with("github.")
                    || matches!(a.as_str(), "git.commit" | "patch.apply" | "checks.run")
            })
    }

    fn within(&self, ceiling: &Self) -> bool {
        self.profile == ceiling.profile
            && self.role == ceiling.role
            && subset(&self.allow, &ceiling.allow)
            && subset(&self.ask, &ceiling.ask)
            && subset(&self.read, &ceiling.read)
            && subset(&self.write, &ceiling.write)
            && subset(&self.checks, &ceiling.checks)
            && subset(&self.delegate, &ceiling.delegate)
            && subset(&ceiling.require, &self.require)
            && self.commands == ceiling.commands
            && self
                .branches
                .iter()
                .all(|b| ceiling.branches.contains(b) || ceiling.allows_branch(b))
    }
}

fn inferred_role(name: &str) -> &'static str {
    match name {
        "implementation" | "implementacao" => "implementation",
        "reviewer" | "revisao" => "reviewer",
        "qa" | "testes" => "qa",
        "gitflow" => "gitflow",
        "release" | "publicacao" => "release",
        _ => "worker",
    }
}

impl OctryxConfig {
    /// Retorna somente o fluxo selecionado, sem ativar fluxos declarados.
    #[must_use]
    pub fn active_workflow(&self) -> Option<&WorkflowConfig> {
        self.workflows.get(self.workflow.as_ref()?)
    }

    /// Procura uma função pelo nome, limitada ao fluxo ativo.
    #[must_use]
    pub fn function(&self, name: &str) -> Option<&FunctionConfig> {
        let flow = self.active_workflow()?;
        if flow.lead != name && !flow.roles.iter().any(|r| r == name) {
            return None;
        }
        self.functions.get(name)
    }

    #[must_use]
    pub fn lead_function(&self) -> Option<(&str, &FunctionConfig)> {
        let name = self.active_workflow()?.lead.as_str();
        Some((name, self.functions.get(name)?))
    }

    fn function_by_kind(&self, kind: &str) -> Option<(&str, &FunctionConfig)> {
        self.active_workflow()?.roles.iter().find_map(|name| {
            let f = self.functions.get(name)?;
            (f.kind() == kind).then_some((name.as_str(), f))
        })
    }

    #[must_use]
    pub fn reviewer_function(&self) -> Option<(&str, &FunctionConfig)> {
        self.function_by_kind("reviewer")
    }

    #[must_use]
    pub fn qa_function(&self) -> Option<(&str, &FunctionConfig)> {
        self.function_by_kind("qa")
    }

    pub(crate) fn resolve_functions(&mut self) -> Result<(), String> {
        use crate::{CodexSandboxMode, LeadSandboxMode, WorkerSandboxMode};
        let leads: BTreeSet<_> = self
            .workflows
            .values()
            .map(|flow| flow.lead.as_str())
            .collect();
        for (name, f) in &mut self.functions {
            if !identifier(name) || !self.agents.contains_key(&f.profile) {
                return Err("invalid function name or unknown agent profile".into());
            }
            f.role.get_or_insert_with(|| {
                if leads.contains(name.as_str()) {
                    "lead".into()
                } else {
                    inferred_role(name).into()
                }
            });
            f.validate(name)?;
        }
        for (name, route) in &self.run.routes {
            let f = self
                .functions
                .get(name)
                .ok_or("route requires a registered function")?;
            if matches!(f.kind(), "reviewer" | "lead")
                || route.profiles().any(|p| !self.agents.contains_key(p))
            {
                return Err(format!("invalid worker route for {name}"));
            }
        }
        for (name, flow) in &self.workflows {
            let error = || {
                format!(
                    "invalid workflows.{name}: check lead, roles, delegation and default = 'deny'"
                )
            };
            if !identifier(name)
                || flow.default != "deny"
                || !distinct(&flow.roles)
                || flow.roles.contains(&flow.lead)
            {
                return Err(error());
            }
            let lead = self.functions.get(&flow.lead).ok_or_else(error)?;
            if lead.kind() != "lead" || !subset(&lead.delegate, &flow.roles) {
                return Err(error());
            }
            let mut unique = BTreeSet::new();
            for role in &flow.roles {
                let f = self.functions.get(role).ok_or_else(error)?;
                if f.kind() == "lead"
                    || (matches!(f.kind(), "reviewer" | "qa") && !unique.insert(f.kind()))
                {
                    return Err(error());
                }
            }
            if !unique.contains("reviewer") {
                return Err(format!("workflows.{name} requires exactly one reviewer"));
            }
        }
        if self.workflow.is_none() {
            return Ok(());
        }
        let (_, lead) = self.lead_function().ok_or("unknown workflow")?;
        if self.policy.lead_sandbox == LeadSandboxMode::None
            || self.policy.worker_sandbox == WorkerSandboxMode::None
        {
            return Err("workflow requires OS sandboxing for lead and workers".into());
        }
        if self.agents[&lead.profile].adapter == "codex"
            && self.policy.codex_lead_sandbox != CodexSandboxMode::None
        {
            return Err("workflow with Codex lead requires policy.codex_lead_sandbox = 'none' and policy.lead_sandbox = 'os'".into());
        }
        let lead_profile = lead.profile.clone();
        let (_, reviewer) = self
            .reviewer_function()
            .ok_or("missing workflow reviewer")?;
        if !self.roles.reviewer.read_only
            || self.roles.reviewer.mode != crate::ExecutionMode::Oneshot
        {
            return Err("workflow requires a read-only oneshot reviewer".into());
        }
        self.roles.reviewer.profile = reviewer.profile.clone();
        self.roles.lead = Some(crate::config::DefaultRoleConfig {
            profile: lead_profile,
        });
        Ok(())
    }

    pub(crate) fn check_function_ceiling(&self, global: &Self) -> Result<(), String> {
        if self.run.routes != global.run.routes
            || self
                .run
                .routes
                .values()
                .flat_map(|r| r.profiles())
                .any(|p| self.agents.get(p) != global.agents.get(p))
        {
            return Err("worker routes and candidate profiles require global configuration".into());
        }
        if global
            .run
            .token_budget
            .is_some_and(|n| self.run.token_budget.is_none_or(|m| m > n))
            || global
                .run
                .agent_budgets
                .iter()
                .any(|(k, n)| self.run.agent_budgets.get(k).is_none_or(|m| m > n))
        {
            return Err("project cannot expand the global token budget".into());
        }
        for (name, f) in &self.functions {
            match global.functions.get(name) {
                Some(original) if !f.within(original) => {
                    return Err(format!("project cannot expand global functions.{name}"));
                }
                None if f.needs_human_policy() => {
                    return Err(format!(
                        "declare privileged functions.{name} in the global configuration"
                    ));
                }
                _ => {}
            }
        }
        if global.workflow.is_some() && global.workflow != self.workflow {
            return Err("project cannot replace the selected global workflow".into());
        }
        let Some(flow) = self.active_workflow() else {
            return Ok(());
        };
        let name = self.workflow.as_ref().expect("active workflow");
        let privileged = std::iter::once(&flow.lead)
            .chain(&flow.roles)
            .any(|n| self.functions[n].needs_human_policy());
        match global.workflows.get(name) {
            Some(original)
                if original.lead != flow.lead || !subset(&flow.roles, &original.roles) =>
            {
                return Err("project cannot expand a global workflow".into());
            }
            None if privileged => {
                return Err("declare privileged workflows in the global configuration".into());
            }
            _ => {}
        }
        for role in std::iter::once(&flow.lead).chain(&flow.roles) {
            let profile = &self.functions[role].profile;
            if global.agents.get(profile) != self.agents.get(profile) {
                return Err(format!(
                    "workflow agent profile {profile} must match the global configuration"
                ));
            }
        }
        let base = &global.policy;
        let effective = &self.policy;
        if !subset(&self.sandbox.strict.read, &global.sandbox.strict.read)
            || !subset(&self.sandbox.strict.write, &global.sandbox.strict.write)
            || !subset(&self.sandbox.strict.domains, &global.sandbox.strict.domains)
            || !subset(
                effective.network_domains.as_deref().unwrap_or_default(),
                base.network_domains.as_deref().unwrap_or_default(),
            )
            || !subset(&effective.lead_writable, &base.lead_writable)
            || !subset(&effective.sandbox_allow_read, &base.sandbox_allow_read)
            || !subset(&base.sandbox_deny_read, &effective.sandbox_deny_read)
            || !subset(&base.deny_patterns, &effective.deny_patterns)
            || !subset(&base.ask_patterns, &effective.ask_patterns)
            || !subset(&effective.trusted_workdirs, &base.trusted_workdirs)
        {
            return Err(
                "project cannot expand global workflow sandbox or network permissions".into(),
            );
        }
        Ok(())
    }
}

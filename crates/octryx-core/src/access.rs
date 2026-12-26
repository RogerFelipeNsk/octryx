//! Limites adicionais do workspace. Nenhum campo acrescenta uma concessão.
use crate::{FunctionConfig, OctryxConfig, api::tools, workspace::Workspace};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Access {
    pub deny: Vec<String>,
    pub functions: BTreeMap<String, Vec<String>>,
    pub read: Option<Vec<String>>,
    pub write: Option<Vec<String>>,
    pub checks: Option<Vec<String>>,
    pub domains: Option<Vec<String>>,
    pub credentials: Option<Vec<String>>,
}

impl Access {
    pub fn empty(&self) -> bool {
        self == &Self::default()
    }
    pub fn denies(&self, name: &str, action: &str) -> bool {
        self.deny
            .iter()
            .chain(self.functions.get(name).into_iter().flatten())
            .any(|a| equivalent(a, action))
    }
}

fn action_group(action: &str) -> &str {
    match action {
        tools::CREATE_TASK => "task.create",
        tools::UPDATE_TASK_BASE => "task.update_base",
        tools::SPAWN_AGENT => "agent.delegate",
        tools::READ_REVIEW => "review.summary",
        tools::GET_PLAYBOOK => "playbook.read",
        tools::PAUSE_RUN => "run.pause",
        tools::END_RUN => "run.end",
        tools::SUBMIT => "task.submit",
        tools::REPORT_PROGRESS => "checks.report",
        _ => action,
    }
}

fn equivalent(deny: &str, action: &str) -> bool {
    let message = |a: &str| {
        matches!(
            a,
            tools::SEND
                | tools::ASK
                | tools::REPLY
                | tools::READ_INBOX
                | tools::ACK
                | tools::WAIT_FOR_EVENTS
                | tools::REPORT_PROGRESS
        )
    };
    action_group(deny) == action_group(action)
        || deny == "message" && message(action)
        || action == "message" && (message(deny) || deny == "checks.report")
        || action == "git.commit" && action_group(deny) == "task.submit"
        || deny == "message" && action == "checks.report"
        || deny == "github" && action.starts_with("github.")
}

fn restrict_paths(roots: &mut Vec<String>, cap: Option<&[String]>) -> Result<(), String> {
    let Some(cap) = cap else { return Ok(()) };
    let mut intersection = Vec::new();
    for path in cap {
        if !crate::functions::valid_path(path) {
            return Err("raiz inválida nas permissões".into());
        }
        for original in roots.iter() {
            if Path::new(path).starts_with(original) {
                intersection.push(path.clone());
            } else if Path::new(original).starts_with(path) {
                intersection.push(original.clone());
            }
        }
    }
    intersection.sort();
    intersection.dedup();
    *roots = intersection;
    Ok(())
}

fn narrow(f: &mut FunctionConfig, name: &str, cap: &Access) -> Result<(), String> {
    f.allow.retain(|a| !cap.denies(name, a));
    f.ask.retain(|a| !cap.denies(name, a));
    restrict_paths(&mut f.read, cap.read.as_deref())?;
    restrict_paths(&mut f.write, cap.write.as_deref())?;
    if !f.permits("project.read") && !f.permits("snapshot.read") {
        f.read.clear();
    }
    // O sandbox inclui as raízes graváveis na leitura do worker.
    if f.permits("contract.write") {
        restrict_paths(&mut f.write, Some(&f.read))?;
    }
    if cap.denies(name, "project.read")
        || (!f.permits("contract.write") && !f.permits("patch.apply"))
    {
        f.write.clear();
    }
    if f.read.is_empty() {
        f.allow
            .retain(|a| !matches!(a.as_str(), "project.read" | "snapshot.read"));
    }
    if f.write.is_empty() {
        f.allow
            .retain(|a| !matches!(a.as_str(), "contract.write" | "patch.apply" | "git.commit"));
    }
    if !f.allows(tools::SPAWN_AGENT) {
        f.delegate.clear();
    }
    if let Some(keys) = &cap.checks {
        f.checks.retain(|k| keys.contains(k));
    }
    if f.checks.is_empty() {
        f.allow.retain(|a| a != "checks.run");
    }
    Ok(())
}

impl Workspace {
    /// Aplica as duas camadas depois da validação global e do projeto.
    pub fn restrict(&self, cfg: &mut OctryxConfig) -> Result<(), String> {
        let p = self.current()?;
        let flow = cfg
            .active_workflow()
            .ok_or("workspace exige workflow com funções e sandbox do sistema")?
            .clone();
        for cap in [&self.manifest.access, &p.access] {
            for name in std::iter::once(&flow.lead).chain(&flow.roles) {
                let f = cfg.functions.get_mut(name).ok_or("função ausente")?;
                narrow(f, name, cap)?;
            }
            if let Some(list) = &cap.domains {
                cfg.sandbox.strict.domains.retain(|d| list.contains(d));
            }
            if let Some(list) = &cap.credentials {
                cfg.sandbox.strict.read.retain(|d| list.contains(d));
            }
        }
        // Credenciais e rede precisam de autorização explícita no projeto.
        if p.access.domains.is_none() {
            cfg.sandbox.strict.domains.clear();
        }
        if p.access.credentials.is_none() {
            cfg.sandbox.strict.read.clear();
        }
        if let Some(list) = &cfg.policy.network_domains {
            cfg.sandbox.strict.domains.retain(|d| list.contains(d));
        }
        cfg.sandbox.strict.write.clear();
        for agent in cfg.agents.values_mut() {
            agent.env_allow.retain(|k| {
                matches!(
                    k.as_str(),
                    "HOME"
                        | "PATH"
                        | "USER"
                        | "TERM"
                        | "LANG"
                        | "TMPDIR"
                        | "SHELL"
                        | "LC_ALL"
                        | "COLORTERM"
                )
            });
            agent.sandbox_writable.clear();
        }
        cfg.resolve_functions()
    }

    pub fn policy(
        &self,
        home: &Path,
    ) -> Result<(OctryxConfig, crate::config::ConfigSources), String> {
        let dir = self.root.join(&self.current()?.path);
        let (mut cfg, sources) = OctryxConfig::load_with_sources(&dir, home)?;
        let global = OctryxConfig::preview(&dir, home, None, Some(""))?.0;
        let flow = cfg
            .active_workflow()
            .ok_or("workspace exige workflow global. Consulte docs/workflows.md")?;
        if !global
            .workflows
            .contains_key(cfg.workflow.as_ref().ok_or("workflow ausente")?)
            || std::iter::once(&flow.lead)
                .chain(&flow.roles)
                .any(|n| !global.functions.contains_key(n))
        {
            return Err(
                "o workflow e as funções do workspace precisam existir na política global".into(),
            );
        }
        self.restrict(&mut cfg)?;
        Ok((cfg, sources))
    }
}

pub fn private_component(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git"
            | ".octryx"
            | ".aws"
            | ".ssh"
            | ".env"
            | ".netrc"
            | ".npmrc"
            | ".codex"
            | ".claude"
            | ".agents"
            | ".gemini"
            | ".kiro"
            | ".kube"
            | ".secrets"
            | "auth.json"
            | "credentials.json"
            | "id_rsa"
            | "id_ed25519"
            | "octryx.toml"
            | "octryx.workspace.toml"
    ) || name.starts_with(".env.")
        || [".pem", ".key", ".pfx", ".p12", ".keychain-db"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

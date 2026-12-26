//! Funções de fluxo: vínculo na criação da sessão, delegação pelo lead e
//! autorização de tools. Sem fluxo ativo o comportamento legado é preservado.
use crate::sessions::{SessionEntry, SessionError, SessionService};
use octryx_core::api::{tools, tools_for_role};
use octryx_core::session::SessionRole;
use octryx_core::{FunctionConfig, OctryxConfig};
use serde_json::{Value, json};
use std::future::Future;
use std::time::Instant;

fn forbidden(msg: &str) -> SessionError {
    SessionError::Forbidden(msg.to_string())
}

/// Resolve a função de uma nova sessão. `None` significa comportamento legado.
pub(crate) fn bind_function(
    config: &OctryxConfig,
    profile: &str,
    role: SessionRole,
    requested: Option<&str>,
    managed: bool,
) -> Result<Option<String>, SessionError> {
    let Some(flow) = config.active_workflow() else {
        return match requested {
            None => Ok(None),
            Some(_) => Err(forbidden("função exige um fluxo ativo")),
        };
    };
    match role {
        SessionRole::Reviewer => Err(forbidden("revisor interativo não é permitido no fluxo")),
        SessionRole::Lead => {
            if requested.is_some_and(|r| r != flow.lead) {
                return Err(forbidden("o lead do fluxo usa a função fixa do fluxo"));
            }
            let (name, f) = config
                .lead_function()
                .ok_or_else(|| forbidden("lead do fluxo sem função"))?;
            if f.profile != profile {
                return Err(forbidden("perfil incompatível com a função do lead"));
            }
            Ok(Some(name.to_string()))
        }
        SessionRole::Worker => {
            if !managed {
                return Err(forbidden("worker do fluxo exige worktree gerenciado"));
            }
            let name = requested.ok_or_else(|| forbidden("worker do fluxo exige função"))?;
            let (_, lead) = config
                .lead_function()
                .ok_or_else(|| forbidden("lead do fluxo sem função"))?;
            let f = config
                .function(name)
                .filter(|f| lead.delegate.iter().any(|d| d == name) && f.kind() != "lead")
                .ok_or_else(|| forbidden("função não delegável pelo lead"))?;
            if f.profile != profile
                && !config
                    .run
                    .routes
                    .get(name)
                    .is_some_and(|r| !r.disabled && r.profiles().any(|p| p == profile))
            {
                return Err(forbidden("perfil incompatível com a função"));
            }
            Ok(Some(name.to_string()))
        }
    }
}

/// Decide perfil e função de um worker delegado. Nega escalada por padrão.
pub(crate) fn delegate(
    config: &OctryxConfig,
    lead: Option<&str>,
    profile: Option<String>,
    function: Option<String>,
) -> Result<(String, Option<String>), SessionError> {
    if config.active_workflow().is_none() {
        if function.is_some() {
            return Err(forbidden("função exige um fluxo ativo"));
        }
        let profile = match profile {
            Some(p) => p,
            None => config
                .roles
                .worker
                .as_ref()
                .map(|r| r.profile.clone())
                .ok_or_else(|| {
                    SessionError::InvalidParams("perfil do worker não definido".into())
                })?,
        };
        return Ok((profile, None));
    }
    let (lead_name, lead_cfg) = config
        .lead_function()
        .ok_or_else(|| forbidden("lead do fluxo sem função"))?;
    if lead != Some(lead_name) {
        return Err(forbidden("somente o lead do fluxo delega"));
    }
    let name = function.ok_or_else(|| forbidden("delegação exige função no fluxo"))?;
    if !lead_cfg.delegate.contains(&name) {
        return Err(forbidden("função não delegável pelo lead"));
    }
    let f = config
        .function(&name)
        .ok_or_else(|| forbidden("função fora do fluxo ativo"))?;
    if profile.as_deref().is_some_and(|p| p != f.profile) {
        return Err(forbidden("perfil diverge da função"));
    }
    Ok((f.profile.clone(), Some(name)))
}

/// Resumo legível das permissões. Nunca inclui `commands`.
pub(crate) fn describe(config: &OctryxConfig, function: Option<&str>) -> Vec<String> {
    let Some(f) = function.and_then(|n| config.function(n)) else {
        return Vec::new();
    };
    let mut out = vec![
        format!("profile: {}", f.profile),
        format!("role: {}", f.kind()),
    ];
    for (label, items) in [
        ("allow", &f.allow),
        ("ask", &f.ask),
        ("read", &f.read),
        ("write", &f.write),
        ("checks", &f.checks),
        ("branches", &f.branches),
        ("delegate", &f.delegate),
        ("require", &f.require),
    ] {
        if !items.is_empty() {
            out.push(format!("{label}: {}", items.join(", ")));
        }
    }
    out
}

fn denied(tool: &str) -> SessionError {
    SessionError::Forbidden(format!("função não autoriza '{tool}'"))
}

fn tools_for(
    role: SessionRole,
    workflow_active: bool,
    function: Option<&FunctionConfig>,
) -> Vec<String> {
    let base = tools_for_role(role);
    match function {
        Some(f) => {
            let mut out: Vec<String> = base
                .iter()
                .filter(|t| f.allows(t))
                .map(|t| (*t).to_string())
                .collect();
            if role == SessionRole::Worker && f.allows(tools::GITHUB) {
                out.push(tools::GITHUB.to_string());
            }
            if role != SessionRole::Reviewer && f.allows(tools::FLOW) {
                out.push(tools::FLOW.to_string());
            }
            out
        }
        None if workflow_active => Vec::new(),
        None => base.iter().map(|t| (*t).to_string()).collect(),
    }
}

impl SessionEntry {
    pub(crate) fn function_config(&self) -> Option<&FunctionConfig> {
        self.config_protegida.function(self.function.as_deref()?)
    }

    fn tool_set(&self) -> Vec<String> {
        tools_for(
            self.role,
            self.config_protegida.active_workflow().is_some() || self.function.is_some(),
            self.function_config(),
        )
    }

    pub(crate) fn ensure_tool(&self, tool: &str) -> Result<(), SessionError> {
        if self.tool_set().iter().any(|t| t == tool) {
            Ok(())
        } else if self.function.is_none() && self.config_protegida.active_workflow().is_none() {
            crate::sessions::ensure_role_allows(self.role, tool)?;
            Err(denied(tool))
        } else {
            Err(denied(tool))
        }
    }

    pub(crate) fn effective_tools(&self) -> Vec<String> {
        self.tool_set()
    }
}

impl SessionService {
    /// Executa `op` registrando apenas ferramenta, ação sanitizada, função,
    /// duração e status. Dados externos da resposta ou do erro não são gravados.
    pub(crate) async fn audit_tool(
        &self,
        token: &str,
        tool: &str,
        action: &str,
        op: impl Future<Output = Result<Value, SessionError>>,
    ) -> Result<Value, SessionError> {
        let entry = self.authenticate(token)?;
        let start = Instant::now();
        let result = op.await;
        let mut action: String = crate::policy::sanitize_summary(action, Some(token))
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            .take(64)
            .collect();
        if action.is_empty() {
            action.push('?');
        }
        let payload = json!({
            "tool": tool,
            "action": action,
            "function": entry.function,
            "duration_ms": u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            "status": if result.is_ok() { "ok" } else { "error" },
        });
        if !entry.is_exited()
            && let Err(err) = crate::sessions::publish_agent_event_with_run(
                self.inner.bus.as_ref(),
                &entry.id,
                "tool_audit",
                None,
                entry.run_id.as_ref(),
                self.inner.clock.now(),
                &payload,
            )
            .await
        {
            tracing::warn!(session = %entry.id, error = %err, "falha ao publicar tool_audit");
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::WorkflowConfig;

    fn cfg(active: bool) -> OctryxConfig {
        let mut c = OctryxConfig::default();
        let f = |role: &str, allow: &[&str], delegate: &[&str]| FunctionConfig {
            profile: "claude".into(),
            role: Some(role.into()),
            allow: allow.iter().map(|s| (*s).to_string()).collect(),
            delegate: delegate.iter().map(|s| (*s).to_string()).collect(),
            commands: [("secret".to_string(), vec!["/bin/true".to_string()])].into(),
            ..FunctionConfig::default()
        };
        c.functions.insert(
            "boss".into(),
            f(
                "lead",
                &["message", "github.prs", "agent.delegate"],
                &["impl"],
            ),
        );
        c.functions.insert(
            "impl".into(),
            f("implementation", &["message", "task.submit"], &[]),
        );
        c.functions.insert("other".into(), f("qa", &[], &[]));
        c.workflows.insert(
            "w".into(),
            WorkflowConfig {
                lead: "boss".into(),
                roles: vec!["impl".into(), "other".into()],
                default: "deny".into(),
            },
        );
        if active {
            c.workflow = Some("w".into());
        }
        c
    }

    #[test]
    fn legacy_without_workflow() {
        let c = cfg(false);
        assert_eq!(
            bind_function(&c, "claude", SessionRole::Lead, None, false).unwrap(),
            None
        );
        assert!(bind_function(&c, "claude", SessionRole::Worker, Some("impl"), true).is_err());
        assert_eq!(
            delegate(&c, None, Some("x".into()), None).unwrap(),
            ("x".into(), None)
        );
        assert!(delegate(&c, None, None, Some("impl".into())).is_err());
    }

    #[test]
    fn bind_in_workflow() {
        let c = cfg(true);
        let b = |r, f, m| bind_function(&c, "claude", r, f, m);
        assert_eq!(
            b(SessionRole::Lead, None, false).unwrap().as_deref(),
            Some("boss")
        );
        assert!(b(SessionRole::Lead, Some("impl"), false).is_err());
        assert!(b(SessionRole::Reviewer, None, true).is_err());
        assert!(b(SessionRole::Worker, Some("impl"), false).is_err());
        assert!(b(SessionRole::Worker, None, true).is_err());
        assert!(b(SessionRole::Worker, Some("other"), true).is_err());
        assert!(bind_function(&c, "outro", SessionRole::Worker, Some("impl"), true).is_err());
        assert_eq!(
            b(SessionRole::Worker, Some("impl"), true)
                .unwrap()
                .as_deref(),
            Some("impl")
        );
    }

    #[test]
    fn delegate_denies_escalation() {
        let c = cfg(true);
        assert!(delegate(&c, Some("boss"), None, None).is_err());
        assert!(delegate(&c, Some("boss"), None, Some("other".into())).is_err());
        assert!(delegate(&c, Some("boss"), Some("x".into()), Some("impl".into())).is_err());
        assert!(delegate(&c, Some("impl"), None, Some("impl".into())).is_err());
        assert_eq!(
            delegate(&c, Some("boss"), None, Some("impl".into())).unwrap(),
            ("claude".into(), Some("impl".into()))
        );
    }

    #[test]
    fn describe_hides_commands() {
        let c = cfg(true);
        let text = describe(&c, Some("boss")).join("\n");
        assert!(
            text.contains("github.prs") && !text.contains("secret") && !text.contains("/bin/true")
        );
        assert!(describe(&c, None).is_empty());
    }

    #[test]
    fn tools_follow_function() {
        let c = cfg(true);
        let lead = tools_for(SessionRole::Lead, true, c.function("boss"));
        assert!(
            lead.contains(&tools::GITHUB.to_string()) && lead.contains(&tools::SEND.to_string())
        );
        assert!(!lead.contains(&tools::FLOW.to_string()));
        let worker = tools_for(SessionRole::Worker, true, c.function("impl"));
        assert!(
            worker.contains(&tools::SUBMIT.to_string())
                && !worker.contains(&tools::GITHUB.to_string())
        );
        let git = FunctionConfig {
            role: Some("gitflow".into()),
            allow: vec!["github.prs".into()],
            ..Default::default()
        };
        assert!(
            tools_for(SessionRole::Worker, true, Some(&git)).contains(&tools::GITHUB.to_string())
        );
        assert!(!tools_for(SessionRole::Worker, false, None).contains(&tools::GITHUB.to_string()));
        assert!(tools_for(SessionRole::Worker, true, None).is_empty());
        assert_eq!(
            tools_for(SessionRole::Worker, false, None).len(),
            tools_for_role(SessionRole::Worker).len()
        );
    }
}

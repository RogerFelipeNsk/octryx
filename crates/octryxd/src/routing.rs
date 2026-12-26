//! Escolha entre perfis previamente autorizados. Nunca executa sondas de clientes.
use crate::{SessionError, SessionService, sessions::SessionEntry};
use octryx_core::{OctryxConfig, TaskId, config::Route};
use std::{os::unix::fs::PermissionsExt, path::Path};

pub(crate) fn same_worktree(data: &Path, project: &Path, worktree: &Path) -> bool {
    let Some(name) = worktree.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let root = data.join("worktrees");
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !worktree.symlink_metadata().is_ok_and(|m| m.is_dir())
        || !worktree
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        || !root
            .canonicalize()
            .is_ok_and(|p| worktree.canonicalize().is_ok_and(|d| d == p.join(name)))
        || !crate::clean::common_git_dir(project)
            .is_some_and(|dir| Some(dir) == crate::clean::common_git_dir(worktree))
    {
        return false;
    }
    crate::git_safe::cmd(worktree)
        .args(["symbolic-ref", "-q", "HEAD"])
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout).trim()
                    == format!("refs/heads/octryx/{name}")
        })
}

fn available(command: &str, path: &str) -> bool {
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if command.contains('/') {
        return Path::new(command).is_absolute() && executable(Path::new(command));
    }
    std::env::split_paths(path)
        .filter(|p| p.is_absolute())
        .any(|dir| executable(&dir.join(command)))
}

fn order(route: &Route, complex: bool) -> &[String] {
    if let Some(p) = &route.pinned {
        return std::slice::from_ref(p);
    }
    if complex && !route.complex.is_empty() {
        &route.complex
    } else {
        &route.standard
    }
}

impl SessionService {
    pub(crate) async fn select_worker(
        &self,
        lead: &SessionEntry,
        cfg: &OctryxConfig,
        route: &Route,
        complex: bool,
        task: Option<&TaskId>,
    ) -> Result<String, SessionError> {
        let reviewer = &cfg.agents[&cfg.roles.reviewer.profile];
        let path = lead
            .inherited_env
            .get("PATH")
            .map(String::as_str)
            .unwrap_or_default();
        let previous = if let Some(id) = task {
            self.inner
                .bus
                .list_sessions(true)
                .await?
                .into_iter()
                .filter(|s| s.task_id.as_ref() == Some(id) && s.state.is_exited())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let mut reason = String::from("nenhum perfil disponível para a função");
        for name in order(route, complex) {
            let candidate = cfg
                .agents
                .get(name)
                .ok_or_else(|| SessionError::Forbidden("perfil fora da configuração".into()))?;
            if name == &cfg.roles.reviewer.profile
                || candidate.adapter == reviewer.adapter
                    && (candidate.adapter != "pty-generic" || candidate.command == reviewer.command)
            {
                reason = "revisão exige cliente independente".into();
                continue;
            }
            if !available(&candidate.command, path) {
                continue;
            }
            if route.pinned.is_none() && previous.iter().filter(|s| s.profile == *name).count() >= 2
            {
                reason = "duas tentativas encerradas para o perfil, escolha outro executor".into();
                continue;
            }
            match self.check_capacity(lead, cfg, name).await {
                Ok(()) => return Ok(name.clone()),
                Err(SessionError::Guardrail(msg)) => reason = msg,
                Err(e) => return Err(e),
            }
        }
        Err(SessionError::Guardrail(reason))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complexity_and_pin_never_append_unlisted_clients() {
        let mut route = Route {
            standard: vec!["kiro".into()],
            complex: vec!["large".into(), "backup".into()],
            ..Default::default()
        };
        assert_eq!(order(&route, false), ["kiro"]);
        assert_eq!(order(&route, true), ["large", "backup"]);
        route.pinned = Some("manual".into());
        assert_eq!(order(&route, true), ["manual"]);
        assert!(!available("./untrusted", "/bin"));
        assert!(available("sh", "/bin"));
    }
}

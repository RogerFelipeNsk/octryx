//! Uma run mantém o projeto escolhido, inclusive depois de uma pausa.
use crate::{SessionError, sessions::SessionEntry};
use octryx_core::{RunId, Task, TaskState, workspace::Workspace};
use std::{fs, path::Path};

type Result<T> = std::result::Result<T, SessionError>;
fn invalid(s: String) -> SessionError {
    SessionError::InvalidParams(s)
}
fn mismatch() -> SessionError {
    SessionError::Forbidden("projeto ou execução divergente do workspace".into())
}

// As PRs e os SHAs avançam durante a execução. A topologia é imutável.
fn topology(mut ws: Workspace) -> Workspace {
    ws.manifest.release = None;
    for p in &mut ws.manifest.projects {
        p.pr = None;
        p.head = None;
        p.target = None;
    }
    ws
}

fn snapshot(data: &Path, run: &RunId) -> std::path::PathBuf {
    data.join("runs").join(run.as_str()).join("workspace.json")
}

pub(crate) fn managed(data: &Path, run: &RunId) -> Result<bool> {
    snapshot(data, run).try_exists().map_err(|_| mismatch())
}

pub(crate) fn binding(
    data: &Path,
    run: &RunId,
    dir: &Path,
    new: bool,
) -> Result<Option<Workspace>> {
    let ws = Workspace::configured(dir).map_err(invalid)?.map(topology);
    if let Some(ws) = &ws {
        ws.current().map_err(invalid)?;
    }
    let path = snapshot(data, run);
    let fail = |e: std::io::Error| SessionError::SpawnFailed(format!("snapshot do workspace: {e}"));
    if new {
        if let Some(ws) = &ws {
            let bytes = serde_json::to_vec(ws).map_err(|_| mismatch())?;
            fs::write(path, bytes).map_err(fail)?;
        }
    } else if path.try_exists().map_err(fail)? {
        let saved: Workspace =
            serde_json::from_slice(&fs::read(path).map_err(fail)?).map_err(|_| mismatch())?;
        if ws.as_ref() != Some(&saved) {
            return Err(mismatch());
        }
    } else if ws.is_some() {
        return Err(mismatch());
    }
    Ok(ws)
}

pub(crate) fn policy(ws: &Workspace) -> Result<octryx_core::OctryxConfig> {
    use std::os::unix::fs::MetadataExt;
    let home = std::env::home_dir().ok_or_else(mismatch)?;
    let cfg = ws.policy(&home).map_err(invalid)?.0;
    for grant in &cfg.sandbox.strict.read {
        let path = octryx_adapters::expand_home_path(grant, &home);
        let meta = path.symlink_metadata().map_err(|_| mismatch())?;
        if !meta.is_file()
            || meta.nlink() != 1
            || path.starts_with(&ws.root)
            || path.canonicalize().map_err(|_| mismatch())? != path
        {
            return Err(SessionError::Forbidden(
                "credencial exige arquivo regular externo ao workspace, sem links".into(),
            ));
        }
    }
    Ok(cfg)
}

pub(crate) fn validate_policy(ws: &Workspace, cfg: &octryx_core::OctryxConfig) -> Result<()> {
    let live = policy(ws)?;
    if crate::runs::aplicar_config_protegida(live.clone(), cfg) != live {
        return Err(SessionError::Forbidden(
            "permissões mudaram, abra nova execução".into(),
        ));
    }
    Ok(())
}

impl crate::SessionService {
    pub(crate) fn project_peer_allowed(
        &self,
        caller: Option<&octryx_core::SessionId>,
        method: &str,
        params: &serde_json::Value,
        confined: bool,
    ) -> bool {
        use crate::security::effective_method_class;
        use octryx_core::api::MethodClass;
        let class = effective_method_class(method, params);
        let token = params
            .get("token")
            .and_then(|v| v.as_str())
            .and_then(|t| self.authenticate(t).ok());
        let entries = self.inner.entries.read().expect("sessions");
        let managed = caller
            .and_then(|id| entries.get(id))
            .is_some_and(|e| e.workspace.is_some());
        if class == Some(MethodClass::HumanRead) {
            return !managed
                && !token.as_ref().is_some_and(|e| e.workspace.is_some())
                && !(caller.is_none()
                    && confined
                    && entries
                        .values()
                        .any(|e| e.workspace.is_some() && !e.is_exited()));
        }
        drop(entries);
        if class != Some(MethodClass::Agent) {
            return true;
        }
        if !managed && !token.as_ref().is_some_and(|e| e.workspace.is_some()) {
            return true;
        }
        token.is_some_and(|e| {
            Some(&e.id) == caller
                && (matches!(
                    method,
                    octryx_core::api::METHOD_AGENT_HANDOFF_DONE
                        | octryx_core::api::METHOD_AGENT_WHOAMI
                ) || !self.is_run_pausing_or_paused(e.run_id.as_ref()))
        })
    }

    pub(crate) fn check_message_scope(
        &self,
        sender: &SessionEntry,
        dest: &octryx_core::Participant,
    ) -> Result<()> {
        if let octryx_core::Participant::Agent(id) = dest {
            let sid = octryx_core::SessionId::new(id.clone()).map_err(|_| mismatch())?;
            let entries = self.inner.entries.read().expect("sessions");
            let other = entries.get(&sid);
            if (sender.workspace.is_some() || other.is_some_and(|e| e.workspace.is_some()))
                && !other.is_some_and(|e| {
                    e.run_id == sender.run_id && e.workspace == sender.workspace && !e.is_exited()
                })
            {
                return Err(mismatch());
            }
        }
        Ok(())
    }
}

impl SessionEntry {
    pub(crate) fn bind_project(&self, task: &mut Task) -> Result<()> {
        if let Some(ws) = &self.workspace {
            let project = ws.current().map_err(invalid)?;
            if task.run_id != self.run_id || (task.repo != "." && task.repo != project.id) {
                return Err(mismatch());
            }
            task.repo = project.id.clone();
            if !task.base_ref_explicit {
                task.base_ref = project.base.clone();
                task.base_ref_explicit = true;
            }
        }
        Ok(())
    }

    pub(crate) fn verify_project(&self, state: &TaskState) -> Result<()> {
        if let Some(ws) = &self.workspace
            && (state.run_id != self.run_id
                || state.contract.as_ref().map(|t| &t.repo) != ws.selected.as_ref())
        {
            return Err(mismatch());
        }
        Ok(())
    }

    pub(crate) fn live_workspace(&self) -> Result<Option<Workspace>> {
        let dir = self.config_dir.as_deref().unwrap_or(&self.spec.workdir);
        let live = Workspace::configured(dir).map_err(invalid)?;
        if live.clone().map(topology) != self.workspace {
            return Err(SessionError::Forbidden(
                "workspace alterado, confira o manifesto e abra nova execução".into(),
            ));
        }
        if let Some(ws) = &live {
            validate_policy(ws, &self.config_protegida)?;
        }
        Ok(live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumed_run_requires_saved_topology() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = root.join("app");
        fs::create_dir(&project).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .current_dir(&project)
                .status()
                .unwrap()
                .success()
        );
        let run = RunId::new("run-project").unwrap();
        fs::create_dir_all(root.join("runs").join(run.as_str())).unwrap();
        let file = root.join(octryx_core::workspace::FILE);
        let config = "[[projects]]\nid='app'\npath='app'\nbase='main'";
        fs::write(&file, config).unwrap();
        let saved = binding(root, &run, &project, true).unwrap();
        fs::write(&file, format!("{config}\npr=1")).unwrap();
        assert_eq!(binding(root, &run, &project, false).unwrap(), saved);
        fs::write(&file, format!("{config}\n[projects.access]\nwrite=[]")).unwrap();
        assert!(binding(root, &run, &project, false).is_err());
        fs::write(&file, config.replace("main", "other")).unwrap();
        assert!(binding(root, &run, &project, false).is_err());
        fs::remove_file(&file).unwrap();
        assert!(binding(root, &run, &project, false).is_err());
    }
}

//! Resolução do endereço do board compartilhado entre clones vinculados.
use super::digest;
use octryx_core::project::{
    BindingStatus, ProjectError, ResolvedProject, authorize_project, resolve_project,
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

pub(super) struct BoardTarget {
    /// Pasta cujo digest identifica `<data_dir>/boards/<digest>/state.v1`.
    pub address: PathBuf,
    /// Aviso exibido ao operador quando o board permanece isolado ou não compartilhado.
    pub warning: Option<String>,
}

const UNSHARED_WARNING: &str = "O board não está compartilhado: mais de uma pasta vinculada já tem estado próprio. Nenhum dado foi apagado, movido ou reescrito.";

pub(super) fn state_path(root: &Path, data: &Path, provider: &str) -> PathBuf {
    let scope = digest(&(root.as_os_str().as_encoded_bytes(), provider));
    data.join("boards").join(scope).join("state.v1")
}

fn has_state(root: &Path, data: &Path, provider: &str) -> bool {
    fs::symlink_metadata(state_path(root, data, provider)).is_ok()
}

fn confirmed_others(resolved: &ResolvedProject, current: &Path, data: &Path) -> Vec<PathBuf> {
    let mut others = BTreeSet::new();
    for dir in &resolved.linked_dirs {
        if dir == current {
            continue;
        }
        let Ok(Some(other)) = resolve_project(dir, data) else {
            continue;
        };
        if !other.managed_worktree
            && other.status == BindingStatus::Linked
            && other.id == resolved.id
            && other.workdir != current
        {
            others.insert(other.workdir);
        }
    }
    others.into_iter().collect()
}

fn pick_address(
    current: &Path,
    data: &Path,
    provider: &str,
    resolved: &ResolvedProject,
) -> BoardTarget {
    // 1. Worktree gerenciado ou vínculo não confirmado: própria pasta.
    if resolved.managed_worktree || resolved.status != BindingStatus::Linked {
        return BoardTarget {
            address: current.to_path_buf(),
            warning: None,
        };
    }
    let others_with_state: Vec<PathBuf> = confirmed_others(resolved, current, data)
        .into_iter()
        .filter(|dir| has_state(dir, data, provider))
        .collect();
    // 2. Pasta vinculada que já tem state.v1 próprio: própria pasta.
    if has_state(current, data, provider) {
        let warning = (!others_with_state.is_empty()).then(|| UNSHARED_WARNING.to_owned());
        return BoardTarget {
            address: current.to_path_buf(),
            warning,
        };
    }
    // 3. Sem estado próprio e outra pasta do mesmo ID tem state.v1: primeira em ordem alfabética.
    if let Some(first) = others_with_state.first() {
        let warning = (others_with_state.len() > 1).then(|| UNSHARED_WARNING.to_owned());
        return BoardTarget {
            address: first.clone(),
            warning,
        };
    }
    // 4. Nenhuma tem estado: própria pasta.
    BoardTarget {
        address: current.to_path_buf(),
        warning: None,
    }
}

/// Resolve o endereço do board para `current`, autorizando apenas a primeira pasta de um ID novo.
pub(super) fn resolve(current: &Path, data: &Path, provider: &str) -> BoardTarget {
    match authorize_project(current, data) {
        Ok(Some(resolved)) => pick_address(current, data, provider, &resolved),
        Err(ProjectError::PathNotLinked { project_id, .. }) => BoardTarget {
            address: current.to_path_buf(),
            warning: Some(format!(
                "Vínculo não confirmado para o projeto '{project_id}'. Este board permanece isolado; para compartilhar com as outras pastas, rode octryx projeto vincular --confirmar."
            )),
        },
        Ok(None) | Err(_) => BoardTarget {
            address: current.to_path_buf(),
            warning: None,
        },
    }
}

/// Resolve o endereço do board sem gravar em `projects.json`.
pub(super) fn resolve_readonly(current: &Path, data: &Path, provider: &str) -> BoardTarget {
    match resolve_project(current, data) {
        Ok(Some(resolved)) => pick_address(current, data, provider, &resolved),
        Ok(None) | Err(_) => BoardTarget {
            address: current.to_path_buf(),
            warning: None,
        },
    }
}

/// Outras pastas vinculadas confirmadas que compartilham o endereço `address`.
pub(super) fn shared_aliases(address: &Path, data: &Path, provider: &str) -> Vec<PathBuf> {
    if !has_state(address, data, provider) {
        return Vec::new();
    }
    let Ok(Some(resolved)) = resolve_project(address, data) else {
        return Vec::new();
    };
    if resolved.managed_worktree || resolved.status != BindingStatus::Linked {
        return Vec::new();
    }
    confirmed_others(&resolved, address, data)
        .into_iter()
        .filter(|other| resolve_readonly(other, data, provider).address == address)
        .collect()
}

/// Verdadeiro quando `run_workdir` é a pasta atual ou outro clone com vínculo confirmado no mesmo ID.
pub(super) fn run_belongs_to_project(current: &Path, run_workdir: &Path, data: &Path) -> bool {
    let Ok(run_canon) = run_workdir.canonicalize() else {
        return false;
    };
    if run_canon == current {
        return true;
    }
    let (Ok(Some(cur)), Ok(Some(other))) = (
        resolve_project(current, data),
        resolve_project(&run_canon, data),
    ) else {
        return false;
    };
    !cur.managed_worktree
        && !other.managed_worktree
        && cur.status == BindingStatus::Linked
        && other.status == BindingStatus::Linked
        && cur.id == other.id
}

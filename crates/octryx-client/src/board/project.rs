//! Resolução do endereço do board compartilhado entre clones vinculados.
use super::digest;
use octryx_core::project::{
    BindingStatus, ProjectError, ProjectRegistry, authorize_project, is_managed_worktree,
    read_project_id, registry_path, resolve_project,
};
use std::{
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

/// Vínculo confirmado de `dir`. O registro local vale mesmo quando a branch atual não traz
/// `octryx/projeto.toml` ou a pasta não está acessível.
fn confirmed(dir: &Path, data: &Path) -> Result<Option<(String, Vec<PathBuf>)>, ProjectError> {
    if is_managed_worktree(dir, data) {
        return Ok(None);
    }
    if let Some(found) = resolve_project(dir, data)? {
        return Ok((found.status == BindingStatus::Linked).then_some((found.id, found.linked_dirs)));
    }
    let registry = ProjectRegistry::load(data)?;
    let mut ids = registry.projects_for_dir(dir);
    match (ids.next(), ids.next()) {
        (None, _) => Ok(None),
        (Some(id), None) => Ok(Some((id.to_owned(), registry.linked_dirs(id).to_vec()))),
        (Some(_), Some(_)) => Err(ProjectError::InvalidRegistry {
            path: registry_path(data),
            reason: format!(
                "a pasta '{}' está vinculada a mais de um projeto; abra uma branch que tenha octryx/projeto.toml",
                dir.display()
            ),
        }),
    }
}

/// Outras pastas do mesmo ID. Só sai quem hoje declara outro projeto.
fn confirmed_others(id: &str, dirs: &[PathBuf], current: &Path) -> Vec<PathBuf> {
    dirs.iter()
        .filter(|dir| dir.as_path() != current)
        .filter(|dir| !matches!(read_project_id(dir), Ok(Some(other)) if other != id))
        .cloned()
        .collect()
}

fn own(current: &Path, warning: Option<String>) -> BoardTarget {
    BoardTarget {
        address: current.to_path_buf(),
        warning,
    }
}

fn pick_address(
    current: &Path,
    data: &Path,
    provider: &str,
    id: &str,
    dirs: &[PathBuf],
) -> BoardTarget {
    let others: Vec<PathBuf> = confirmed_others(id, dirs, current)
        .into_iter()
        .filter(|dir| has_state(dir, data, provider))
        .collect();
    let mine = has_state(current, data, provider);
    let split = others.len() + usize::from(mine) > 1;
    let address = match others.first() {
        Some(first) if !mine => first.as_path(),
        _ => current,
    };
    own(address, split.then(|| UNSHARED_WARNING.to_owned()))
}

/// Resolve o endereço do board para `current`, autorizando apenas a primeira pasta de um ID novo.
/// Sem conseguir conferir o vínculo, só segue quem já tem estado próprio. Os demais recebem erro,
/// para não abrir um board vazio no lugar do compartilhado.
pub(super) fn resolve(current: &Path, data: &Path, provider: &str) -> anyhow::Result<BoardTarget> {
    let found = authorize_project(current, data).and_then(|_| confirmed(current, data));
    Ok(match found {
        Ok(Some((id, dirs))) => pick_address(current, data, provider, &id, &dirs),
        Ok(None) => own(current, None),
        Err(ProjectError::PathNotLinked { project_id, .. }) => own(
            current,
            Some(format!(
                "Vínculo não confirmado para o projeto '{project_id}'. Este board permanece isolado; para compartilhar com as outras pastas, rode octryx projeto vincular --confirmar."
            )),
        ),
        Err(err) if has_state(current, data, provider) => own(
            current,
            Some(format!(
                "Não foi possível conferir o vínculo do projeto: {err}"
            )),
        ),
        Err(err) => anyhow::bail!("não foi possível conferir o vínculo do projeto: {err}"),
    })
}

/// Outras pastas vinculadas confirmadas que compartilham o endereço `address`.
pub(super) fn shared_aliases(address: &Path, data: &Path, provider: &str) -> Vec<PathBuf> {
    let Ok(Some((id, dirs))) = confirmed(address, data) else {
        return Vec::new();
    };
    confirmed_others(&id, &dirs, address)
        .into_iter()
        .filter(|other| pick_address(other, data, provider, &id, &dirs).address == address)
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

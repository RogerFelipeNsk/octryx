//! Plano de spawn (dados puros) e materialização no worktree / `session_dir`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use tracing::debug;

use crate::error::AdapterError;
use crate::marker::contents_have_marker;
use crate::spec::SessionSpec;

/// Onde um [`PlannedFile`] é gravado.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileLocation {
    /// Sob [`SessionSpec::session_dir`], fora do repositório.
    SessionDir,
    /// Sob [`SessionSpec::workdir`].
    Workdir,
}

/// Arquivo que o adapter quer criar. `path` é relativo à localização.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    /// Raiz em que `path` é resolvido.
    pub location: FileLocation,
    /// Caminho relativo, sem `..`.
    pub path: PathBuf,
    /// Conteúdo textual (JSON, Markdown, settings).
    pub contents: String,
    /// `true` quando o arquivo é do Octryx e traz o marcador da sessão (F6).
    pub marker: bool,
}

/// `SHELL` explícito no plano. Neutro (`/bin/sh`): o `portable-pty` copiaria o do
/// pai depois do `env_clear`; a Trilha A fixou o default do PTY em `/bin/sh`.
#[must_use]
pub fn explicit_shell() -> String {
    "/bin/sh".to_string()
}

/// Ambiente base dos adapters de harness: token vazio (o launcher preenche) e `SHELL`.
pub(crate) fn token_and_shell_env(token_env: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    env.insert(token_env.to_string(), String::new());
    env.insert("SHELL".to_string(), explicit_shell());
    env
}

/// Como subir o processo e quais arquivos acompanham a sessão. Sem I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnPlan {
    /// Programa do processo filho.
    pub program: String,
    /// Argumentos, sem o programa.
    pub args: Vec<String>,
    /// Ambiente explícito. O filho não herda o ambiente do pai (F3); quem spawna usa só este mapa.
    pub env: BTreeMap<String, String>,
    /// Arquivos a gravar em `materialize`.
    pub files: Vec<PlannedFile>,
    /// Padrões acrescentados a `.git/info/exclude` do worktree.
    pub git_exclude: Vec<String>,
    /// Avisos para o launcher (arquivo do usuário preservado, versão, etc.).
    pub warnings: Vec<String>,
}

/// Grava os arquivos do plano e acrescenta `git_exclude` ao exclude do worktree.
///
/// Recusa sobrescrever um arquivo que não tenha o marcador desta sessão. Arquivos
/// com `marker: true` precisam já trazer o marcador no `contents`.
pub fn materialize(plan: &SpawnPlan, spec: &SessionSpec) -> Result<(), AdapterError> {
    debug!(
        session = %spec.session_id,
        files = plan.files.len(),
        excludes = plan.git_exclude.len(),
        "materialize"
    );
    if plan
        .files
        .iter()
        .any(|file| file.location == FileLocation::SessionDir)
    {
        fs::create_dir_all(&spec.session_dir)?;
    }
    let resolved = resolve_all(plan, spec)?;
    for (file, dest) in plan.files.iter().zip(resolved.iter()) {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(dest, &file.contents)?;
    }
    if !plan.git_exclude.is_empty() {
        upsert_exclude(plan, spec)?;
    }
    Ok(())
}

/// Remove só arquivos cujo conteúdo tem o marcador da sessão e as linhas de exclude desta sessão.
pub fn cleanup(plan: &SpawnPlan, spec: &SessionSpec) -> Result<(), AdapterError> {
    debug!(session = %spec.session_id, "cleanup");
    let session_id = spec.session_id.as_str();
    for file in &plan.files {
        if !file.marker {
            continue;
        }
        let root = location_root(file.location, spec);
        if !root.exists() {
            continue;
        }
        let dest = relative_under(root, &file.path)?;
        if !dest.exists() {
            continue;
        }
        if !dest.is_file() {
            continue;
        }
        let current = match fs::read_to_string(&dest) {
            Ok(current) => current,
            Err(err) if err.kind() == std::io::ErrorKind::InvalidData => continue,
            Err(err) => return Err(err.into()),
        };
        if !contents_have_marker(&current, session_id) {
            continue;
        }
        fs::remove_file(&dest)?;
        // Kiro V3 may leave a same-session backup while normalizing its agent
        // file. Remove only that adjacent backup and only when it has our marker.
        if file.location == FileLocation::Workdir
            && file.path.starts_with(".kiro/agents")
            && file.path.extension().is_some_and(|ext| ext == "json")
        {
            let backup = PathBuf::from(format!("{}.bak", dest.display()));
            if backup.is_file()
                && fs::read_to_string(&backup)
                    .is_ok_and(|contents| contents_have_marker(&contents, session_id))
            {
                fs::remove_file(backup)?;
            }
        }
        remove_empty_parents(&dest, root)?;
    }
    if !plan.git_exclude.is_empty() {
        remove_exclude_block(spec)?;
    }
    Ok(())
}

fn resolve_all(plan: &SpawnPlan, spec: &SessionSpec) -> Result<Vec<PathBuf>, AdapterError> {
    let mut out = Vec::with_capacity(plan.files.len());
    for file in &plan.files {
        let root = location_root(file.location, spec);
        if !root.is_dir() {
            return Err(AdapterError::path_escape(root));
        }
        let dest = relative_under(root, &file.path)?;
        ensure_inside(root, &dest)?;
        if file.marker && !contents_have_marker(&file.contents, spec.session_id.as_str()) {
            return Err(AdapterError::MissingMarker {
                path: dest.display().to_string(),
            });
        }
        if dest.exists() {
            if !dest.is_file() {
                return Err(AdapterError::NotAFile {
                    path: dest.display().to_string(),
                });
            }
            let current = match fs::read_to_string(&dest) {
                Ok(current) => current,
                Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                    return Err(AdapterError::unmarked(&dest));
                }
                Err(err) => return Err(err.into()),
            };
            if !contents_have_marker(&current, spec.session_id.as_str()) {
                return Err(AdapterError::unmarked(&dest));
            }
            if !file.marker {
                return Err(AdapterError::unmarked(&dest));
            }
        }
        out.push(dest);
    }
    Ok(out)
}

fn location_root(location: FileLocation, spec: &SessionSpec) -> &Path {
    match location {
        FileLocation::SessionDir => &spec.session_dir,
        FileLocation::Workdir => &spec.workdir,
    }
}

fn relative_under(root: &Path, rel: &Path) -> Result<PathBuf, AdapterError> {
    if rel.as_os_str().is_empty()
        || rel.is_absolute()
        || rel
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(AdapterError::path_escape(rel));
    }
    Ok(root.join(rel))
}

fn ensure_inside(root: &Path, dest: &Path) -> Result<(), AdapterError> {
    let root_canon = root
        .canonicalize()
        .map_err(|_| AdapterError::path_escape(root))?;
    let anchor = existing_ancestor(dest).unwrap_or(root);
    let anchor_canon = anchor
        .canonicalize()
        .map_err(|_| AdapterError::path_escape(dest))?;
    if anchor_canon == root_canon || anchor_canon.starts_with(&root_canon) {
        Ok(())
    } else {
        Err(AdapterError::path_escape(dest))
    }
}

fn existing_ancestor(path: &Path) -> Option<&Path> {
    let mut cursor = Some(path);
    while let Some(current) = cursor {
        if current.exists() {
            return Some(current);
        }
        cursor = current.parent();
    }
    None
}

fn remove_empty_parents(path: &Path, root: &Path) -> Result<(), AdapterError> {
    let mut dir = path.parent();
    while let Some(current) = dir {
        if current == root || !current.starts_with(root) {
            break;
        }
        let is_empty = fs::read_dir(current)?.next().is_none();
        if !is_empty {
            break;
        }
        fs::remove_dir(current)?;
        dir = current.parent();
    }
    Ok(())
}

fn upsert_exclude(plan: &SpawnPlan, spec: &SessionSpec) -> Result<(), AdapterError> {
    let patterns = normalize_patterns(&plan.git_exclude)?;
    let block = exclude_block(spec.session_id.as_str(), &patterns);
    let path = match exclude_path(spec) {
        Ok(path) => path,
        Err(AdapterError::GitDirNotFound { .. })
            if spec.role == octryx_core::SessionRole::Lead
                && outside_repository(&spec.workdir)? =>
        {
            // A pasta do lead pode agrupar vários repositórios independentes.
            // Não crie metadados Git nem escolha um dos filhos.
            return Ok(());
        }
        Err(err) => return Err(err),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let current = if path.is_file() {
        fs::read_to_string(&path)?
    } else {
        String::new()
    };
    let next = upsert_block(&current, spec.session_id.as_str(), &block);
    if next != current {
        fs::write(&path, next)?;
    }
    Ok(())
}

fn remove_exclude_block(spec: &SessionSpec) -> Result<(), AdapterError> {
    let path = match exclude_path(spec) {
        Ok(path) => path,
        Err(AdapterError::GitDirNotFound { .. }) => return Ok(()),
        Err(err) => return Err(err),
    };
    if !path.is_file() {
        return Ok(());
    }
    let current = fs::read_to_string(&path)?;
    let next = strip_block(&current, spec.session_id.as_str());
    if next == current {
        return Ok(());
    }
    if next.is_empty() {
        fs::remove_file(path)?;
    } else {
        fs::write(path, next)?;
    }
    Ok(())
}

fn normalize_patterns(patterns: &[String]) -> Result<Vec<String>, AdapterError> {
    let mut out = Vec::with_capacity(patterns.len());
    for pattern in patterns {
        if pattern.is_empty() || pattern.chars().any(|ch| ch == '\n' || ch == '\r') {
            return Err(AdapterError::InvalidExclude {
                pattern: pattern.clone(),
            });
        }
        out.push(pattern.clone());
    }
    Ok(out)
}

fn exclude_block(session_id: &str, patterns: &[String]) -> String {
    let mut block = format!("# BEGIN octryx {session_id}\n");
    for pattern in patterns {
        block.push_str(pattern);
        block.push('\n');
    }
    block.push_str(&format!("# END octryx {session_id}\n"));
    block
}

fn upsert_block(current: &str, session_id: &str, block: &str) -> String {
    let stripped = strip_block(current, session_id);
    append_block(&stripped, block)
}

fn append_block(current: &str, block: &str) -> String {
    let mut out = current.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(block);
    out
}

fn strip_block(current: &str, session_id: &str) -> String {
    let begin = format!("# BEGIN octryx {session_id}\n");
    let end = format!("# END octryx {session_id}\n");
    let Some(start) = current.find(&begin) else {
        return current.to_string();
    };
    let Some(rel_end) = current[start..].find(&end) else {
        return current.to_string();
    };
    let end_idx = start + rel_end + end.len();
    let mut out = String::with_capacity(current.len());
    out.push_str(&current[..start]);
    out.push_str(&current[end_idx..]);
    out
}

/// Não omita o exclude em subpastas de um repositório ou com .git inacessível.
fn outside_repository(workdir: &Path) -> std::io::Result<bool> {
    for directory in workdir.canonicalize()?.ancestors() {
        match fs::symlink_metadata(directory.join(".git")) {
            Ok(_) => return Ok(false),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

fn exclude_path(spec: &SessionSpec) -> Result<PathBuf, AdapterError> {
    let git_dir = git_dir(&spec.workdir)?;
    Ok(git_dir.join("info").join("exclude"))
}

fn git_dir(workdir: &Path) -> Result<PathBuf, AdapterError> {
    let dot_git = workdir.join(".git");
    if dot_git.is_dir() {
        return Ok(dot_git);
    }
    if dot_git.is_file() {
        let text = fs::read_to_string(&dot_git)?;
        let line = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))
            .ok_or_else(|| AdapterError::InvalidGitDir {
                reason: "arquivo .git sem linha gitdir:".to_string(),
            })?;
        let raw = line.trim();
        if raw.is_empty() {
            return Err(AdapterError::InvalidGitDir {
                reason: "gitdir vazio".to_string(),
            });
        }
        let path = PathBuf::from(raw);
        let abs = if path.is_absolute() {
            path
        } else {
            workdir.join(path)
        };
        if !abs.is_dir() {
            return Err(AdapterError::InvalidGitDir {
                reason: format!("gitdir inexistente: {}", abs.display()),
            });
        }
        return Ok(abs);
    }
    Err(AdapterError::GitDirNotFound {
        workdir: workdir.display().to_string(),
    })
}

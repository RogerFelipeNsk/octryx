//! Identificação versionada de projeto (`octryx/projeto.toml`) e registro local de vínculos (`<data_dir>/projects.json`).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use ulid::Ulid;

/// Pasta versionada de metadados do projeto dentro do repositório.
pub const PROJECT_DIR: &str = "octryx";
/// Caminho relativo do manifesto versionado de identificação do projeto.
pub const PROJECT_FILE: &str = "octryx/projeto.toml";
/// Nome do registro local de vínculos em `<data_dir>`.
pub const REGISTRY_FILE: &str = "projects.json";
/// Nome do arquivo de trava do registro local em `<data_dir>`.
pub const REGISTRY_LOCK_FILE: &str = "projects.lock";
/// Prazo máximo para aguardar a trava de `projects.lock`.
pub const REGISTRY_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const REGISTRY_LOCK_POLL: Duration = Duration::from_millis(10);
/// Subpasta de worktrees gerenciados pelo daemon em `<data_dir>`.
pub const WORKTREES_DIR: &str = "worktrees";
/// Tamanho máximo do ID de projeto (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`).
pub const MAX_PROJECT_ID_LEN: usize = 64;
/// Limite de tamanho do arquivo `octryx/projeto.toml` (16 KiB).
pub const MAX_MANIFEST_BYTES: u64 = 16 * 1024;
/// Limite de tamanho do arquivo `<data_dir>/projects.json` (1 MiB).
pub const MAX_REGISTRY_BYTES: u64 = 1024 * 1024;

/// Erros ao ler, validar ou vincular a identidade de um projeto.
#[derive(Debug, Error)]
pub enum ProjectError {
    #[error(
        "id de projeto inválido '{0}': use 1 a 64 caracteres ASCII começando por letra ou dígito (^[A-Za-z0-9][A-Za-z0-9_-]{{0,63}}$)"
    )]
    InvalidId(String),
    #[error("link simbólico rejeitado em '{0}'")]
    Symlink(PathBuf),
    #[error("manifesto '{path}' excede o limite ({size} > {max} bytes)")]
    ManifestTooLarge { path: PathBuf, size: u64, max: u64 },
    #[error("registro '{path}' excede o limite ({size} > {max} bytes)")]
    RegistryTooLarge { path: PathBuf, size: u64, max: u64 },
    #[error("manifesto inválido em '{path}': {reason}")]
    InvalidManifest { path: PathBuf, reason: String },
    #[error("registro inválido em '{path}': {reason}")]
    InvalidRegistry { path: PathBuf, reason: String },
    #[error(
        "tempo esgotado ({timeout_ms} ms) ao aguardar trava do registro '{}'",
        path.display()
    )]
    RegistryLockTimeout { path: PathBuf, timeout_ms: u64 },
    #[error(
        "pasta '{workdir}' não está vinculada ao projeto '{project_id}' (já vinculado a: {linked}); confirme com `octryx projeto vincular --confirmar`",
        workdir = workdir.display(),
        linked = format_paths(linked_dirs)
    )]
    PathNotLinked {
        project_id: String,
        workdir: PathBuf,
        linked_dirs: Vec<PathBuf>,
    },
    #[error(
        "worktree gerenciado pelo daemon em '{}' não pode ser vinculado como pasta de projeto",
        workdir.display()
    )]
    ManagedWorktree { workdir: PathBuf },
    #[error("falha de E/S em '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn format_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Conteúdo de `octryx/projeto.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectManifest {
    pub id: String,
}

/// Estado do vínculo entre o `workdir` atual e um `project_id` no registro local.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BindingStatus {
    /// A pasta canônica atual está autorizada para este `project_id`.
    Linked,
    /// O `project_id` ainda não aparece em `projects.json` (a primeira pasta pode ser vinculada).
    Unbound,
    /// O `project_id` já está vinculado a outra(s) pasta(s); exige confirmação humana.
    PendingConfirmation { linked_dirs: Vec<PathBuf> },
    /// O caminho está sob `<data_dir>/worktrees` e não conta como segunda pasta.
    ManagedWorktree,
}

/// Resultado de tentar registrar ou conferir um vínculo em memória.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindOutcome {
    /// Primeira pasta autorizada para um ID novo.
    AuthorizedFirst,
    /// Pasta já estava vinculada ao ID.
    AlreadyLinked,
    /// Segunda pasta distinta recusada automaticamente até confirmação humana.
    Conflict { linked_dirs: Vec<PathBuf> },
    /// Worktree gerenciado em `<data_dir>/worktrees`: ignorado como segunda pasta.
    ManagedWorktree,
}

/// Projeto resolvido para um `workdir` em relação a `<data_dir>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedProject {
    pub id: String,
    pub workdir: PathBuf,
    pub managed_worktree: bool,
    pub status: BindingStatus,
    pub linked_dirs: Vec<PathBuf>,
}

/// Registro local em `<data_dir>/projects.json`: mapeia `project_id` para a lista ordenada
/// de pastas canônicas autorizadas.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProjectRegistry {
    entries: BTreeMap<String, Vec<PathBuf>>,
}

/// Valida um ID de projeto: `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`.
pub fn validate_project_id(id: &str) -> Result<(), ProjectError> {
    let bytes = id.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= MAX_PROJECT_ID_LEN
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(ProjectError::InvalidId(id.to_string()))
    }
}

/// Caminho do arquivo de registro local em `<data_dir>`.
#[must_use]
pub fn registry_path(data_dir: &Path) -> PathBuf {
    data_dir.join(REGISTRY_FILE)
}

/// Caminho do arquivo de trava do registro local em `<data_dir>`.
#[must_use]
pub fn registry_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join(REGISTRY_LOCK_FILE)
}

/// Lê e valida `<root>/octryx/projeto.toml`, retornando `Ok(None)` quando ausente.
///
/// Rejeita symlinks em `octryx` ou `octryx/projeto.toml`, arquivos maiores que 16 KiB,
/// campos desconhecidos, TOML inválido e IDs fora do formato permitido.
pub fn read_project_manifest(root: &Path) -> Result<Option<ProjectManifest>, ProjectError> {
    let dir = root.join(PROJECT_DIR);
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ProjectError::Symlink(dir));
            }
            if !meta.is_dir() {
                return Err(ProjectError::InvalidManifest {
                    path: dir,
                    reason: "octryx precisa ser um diretório".to_string(),
                });
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ProjectError::Io {
                path: dir,
                source: err,
            });
        }
    }

    let file_path = root.join(PROJECT_FILE);
    let Some(bytes) = read_regular_no_symlink(&file_path, MAX_MANIFEST_BYTES, true)? else {
        return Ok(None);
    };
    let text = String::from_utf8(bytes).map_err(|err| ProjectError::InvalidManifest {
        path: file_path.clone(),
        reason: format!("UTF-8 inválido: {err}"),
    })?;
    let manifest: ProjectManifest =
        toml::from_str(&text).map_err(|err| ProjectError::InvalidManifest {
            path: file_path,
            reason: err.to_string(),
        })?;
    validate_project_id(&manifest.id)?;
    Ok(Some(manifest))
}

/// Lê apenas o campo `id` de `<root>/octryx/projeto.toml`, retornando `Ok(None)` quando ausente.
pub fn read_project_id(root: &Path) -> Result<Option<String>, ProjectError> {
    Ok(read_project_manifest(root)?.map(|m| m.id))
}

/// `true` quando `path` está estritamente dentro de `<data_dir>/worktrees`.
///
/// Resolve symlinks apenas em prefixos existentes para lidar com `/var` -> `/private/var`
/// no macOS sem permitir escapes por `..` nem aceitar que `<data_dir>/worktrees` seja symlink.
#[must_use]
pub fn is_managed_worktree(path: &Path, data_dir: &Path) -> bool {
    let wt_dir = data_dir.join(WORKTREES_DIR);
    if let Ok(meta) = fs::symlink_metadata(&wt_dir)
        && meta.file_type().is_symlink()
    {
        return false;
    }
    let norm_wt = normalize_path(&wt_dir);
    let norm_path = normalize_path(path);
    norm_path != norm_wt && norm_path.starts_with(&norm_wt)
}

impl ProjectRegistry {
    /// Carrega `<data_dir>/projects.json`. Retorna registro vazio quando o arquivo ou `data_dir`
    /// não existe. Rejeita symlinks em `<data_dir>` ou `projects.json`.
    pub fn load(data_dir: &Path) -> Result<Self, ProjectError> {
        let data_dir = strip_trailing_separators(data_dir);
        match fs::symlink_metadata(&data_dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(ProjectError::Symlink(data_dir));
                }
                if !meta.is_dir() {
                    return Err(ProjectError::InvalidRegistry {
                        path: data_dir,
                        reason: "data_dir precisa ser um diretório".to_string(),
                    });
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(ProjectError::Io {
                    path: data_dir,
                    source: err,
                });
            }
        }

        let path = registry_path(&data_dir);
        let Some(bytes) = read_regular_no_symlink(&path, MAX_REGISTRY_BYTES, false)? else {
            return Ok(Self::default());
        };
        let mut registry: Self =
            serde_json::from_slice(&bytes).map_err(|err| ProjectError::InvalidRegistry {
                path: path.clone(),
                reason: err.to_string(),
            })?;
        for (id, dirs) in &mut registry.entries {
            validate_project_id(id)?;
            dirs.sort();
            dirs.dedup();
        }
        Ok(registry)
    }

    /// Grava `<data_dir>/projects.json` de forma atômica (arquivo temporário no mesmo diretório
    /// + rename) com permissão `0o600`, sem seguir symlinks em `<data_dir>` ou `projects.json`.
    pub fn save(&self, data_dir: &Path) -> Result<(), ProjectError> {
        let data_dir = strip_trailing_separators(data_dir);
        ensure_data_dir(&data_dir)?;
        let target = registry_path(&data_dir);
        reject_symlink_if_exists(&target)?;

        for id in self.entries.keys() {
            validate_project_id(id)?;
        }

        let mut normalized = self.clone();
        for dirs in normalized.entries.values_mut() {
            dirs.sort();
            dirs.dedup();
        }
        let mut payload = serde_json::to_vec_pretty(&normalized).map_err(|err| {
            ProjectError::InvalidRegistry {
                path: target.clone(),
                reason: err.to_string(),
            }
        })?;
        payload.push(b'\n');

        let tmp_name = format!(
            ".{REGISTRY_FILE}.{}.{}.tmp",
            std::process::id(),
            Ulid::generate()
        );
        let tmp_path = data_dir.join(tmp_name);
        let mut file = open_private_new(&tmp_path).map_err(|source| ProjectError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        let write_result = (|| -> Result<(), ProjectError> {
            file.write_all(&payload)
                .map_err(|source| ProjectError::Io {
                    path: tmp_path.clone(),
                    source,
                })?;
            set_private_mode(&tmp_path, 0o600)?;
            file.sync_all().map_err(|source| ProjectError::Io {
                path: tmp_path.clone(),
                source,
            })?;
            drop(file);
            // Revalida imediatamente antes do rename para reduzir janela de corrida.
            reject_symlink_if_exists(&data_dir)?;
            reject_symlink_if_exists(&target)?;
            fs::rename(&tmp_path, &target).map_err(|source| ProjectError::Io {
                path: target.clone(),
                source,
            })?;
            if let Ok(dir) = File::open(&data_dir) {
                let _ = dir.sync_all();
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Pastas canônicas atualmente vinculadas ao `project_id`.
    #[must_use]
    pub fn linked_dirs(&self, project_id: &str) -> &[PathBuf] {
        self.entries.get(project_id).map_or(&[], Vec::as_slice)
    }

    /// ID ao qual a pasta canônica `dir` está vinculada, quando é exatamente um.
    #[must_use]
    pub fn project_for_dir(&self, dir: &Path) -> Option<&str> {
        let mut ids = self
            .entries
            .iter()
            .filter(|(_, dirs)| dirs.iter().any(|d| d == dir))
            .map(|(id, _)| id.as_str());
        ids.next().filter(|_| ids.next().is_none())
    }

    /// Consulta (sem alterar o registro) o estado de vínculo de `workdir` para `project_id`.
    pub fn status_for(
        &self,
        project_id: &str,
        workdir: &Path,
        data_dir: &Path,
    ) -> Result<BindingStatus, ProjectError> {
        validate_project_id(project_id)?;
        if is_managed_worktree(workdir, data_dir) {
            return Ok(BindingStatus::ManagedWorktree);
        }
        let canon = canonicalize_dir(workdir)?;
        let linked = self.linked_dirs(project_id);
        if linked.is_empty() {
            Ok(BindingStatus::Unbound)
        } else if linked.iter().any(|p| p == &canon) {
            Ok(BindingStatus::Linked)
        } else {
            Ok(BindingStatus::PendingConfirmation {
                linked_dirs: linked.to_vec(),
            })
        }
    }

    /// Autoriza automaticamente apenas a primeira pasta canônica de um ID novo.
    ///
    /// Uma segunda pasta distinta NÃO é adicionada automaticamente (retorna `Conflict`).
    /// Worktrees gerenciados em `<data_dir>/worktrees` não contam como segunda pasta.
    pub fn authorize_or_check(
        &mut self,
        project_id: &str,
        workdir: &Path,
        data_dir: &Path,
    ) -> Result<BindOutcome, ProjectError> {
        validate_project_id(project_id)?;
        if is_managed_worktree(workdir, data_dir) {
            return Ok(BindOutcome::ManagedWorktree);
        }
        let canon = canonicalize_dir(workdir)?;
        let dirs = self.entries.entry(project_id.to_string()).or_default();
        if dirs.is_empty() {
            dirs.push(canon);
            return Ok(BindOutcome::AuthorizedFirst);
        }
        if dirs.iter().any(|p| p == &canon) {
            return Ok(BindOutcome::AlreadyLinked);
        }
        Ok(BindOutcome::Conflict {
            linked_dirs: dirs.clone(),
        })
    }

    /// Vincula explicitamente `workdir` ao `project_id` após confirmação humana.
    ///
    /// Recusa worktrees gerenciados em `<data_dir>/worktrees`.
    pub fn bind_confirmed(
        &mut self,
        project_id: &str,
        workdir: &Path,
        data_dir: &Path,
    ) -> Result<BindOutcome, ProjectError> {
        validate_project_id(project_id)?;
        if is_managed_worktree(workdir, data_dir) {
            return Err(ProjectError::ManagedWorktree {
                workdir: workdir.to_path_buf(),
            });
        }
        let canon = canonicalize_dir(workdir)?;
        let dirs = self.entries.entry(project_id.to_string()).or_default();
        let was_empty = dirs.is_empty();
        if dirs.iter().any(|p| p == &canon) {
            return Ok(BindOutcome::AlreadyLinked);
        }
        dirs.push(canon);
        dirs.sort();
        dirs.dedup();
        Ok(if was_empty {
            BindOutcome::AuthorizedFirst
        } else {
            BindOutcome::AlreadyLinked
        })
    }
}

/// Resolve o projeto para `workdir` sem alterar `<data_dir>/projects.json`.
///
/// Retorna `Ok(None)` quando `<workdir>/octryx/projeto.toml` não existe.
pub fn resolve_project(
    workdir: &Path,
    data_dir: &Path,
) -> Result<Option<ResolvedProject>, ProjectError> {
    let Some(manifest) = read_project_manifest(workdir)? else {
        return Ok(None);
    };
    let managed_worktree = is_managed_worktree(workdir, data_dir);
    let canon = canonicalize_dir(workdir)?;
    let registry = ProjectRegistry::load(data_dir)?;
    let status = registry.status_for(&manifest.id, &canon, data_dir)?;
    let linked_dirs = registry.linked_dirs(&manifest.id).to_vec();
    Ok(Some(ResolvedProject {
        id: manifest.id,
        workdir: canon,
        managed_worktree,
        status,
        linked_dirs,
    }))
}

/// Resolve o projeto de `workdir` autorizando automaticamente apenas a primeira pasta de um ID novo.
///
/// Se `workdir` for uma segunda pasta distinta para um ID já vinculado, retorna
/// `Err(ProjectError::PathNotLinked)` sem alterar `projects.json`. Worktrees gerenciados em
/// `<data_dir>/worktrees` não contam como segunda pasta nem alteram `projects.json`.
pub fn authorize_project(
    workdir: &Path,
    data_dir: &Path,
) -> Result<Option<ResolvedProject>, ProjectError> {
    let Some(manifest) = read_project_manifest(workdir)? else {
        return Ok(None);
    };
    let managed_worktree = is_managed_worktree(workdir, data_dir);
    let canon = canonicalize_dir(workdir)?;
    let _lock = acquire_registry_lock(data_dir, REGISTRY_LOCK_TIMEOUT)?;
    let mut registry = ProjectRegistry::load(data_dir)?;
    match registry.authorize_or_check(&manifest.id, &canon, data_dir)? {
        BindOutcome::AuthorizedFirst => {
            registry.save(data_dir)?;
            let linked_dirs = registry.linked_dirs(&manifest.id).to_vec();
            Ok(Some(ResolvedProject {
                id: manifest.id,
                workdir: canon,
                managed_worktree,
                status: BindingStatus::Linked,
                linked_dirs,
            }))
        }
        BindOutcome::AlreadyLinked => {
            let linked_dirs = registry.linked_dirs(&manifest.id).to_vec();
            Ok(Some(ResolvedProject {
                id: manifest.id,
                workdir: canon,
                managed_worktree,
                status: BindingStatus::Linked,
                linked_dirs,
            }))
        }
        BindOutcome::ManagedWorktree => {
            let linked_dirs = registry.linked_dirs(&manifest.id).to_vec();
            Ok(Some(ResolvedProject {
                id: manifest.id,
                workdir: canon,
                managed_worktree: true,
                status: BindingStatus::ManagedWorktree,
                linked_dirs,
            }))
        }
        BindOutcome::Conflict { linked_dirs } => Err(ProjectError::PathNotLinked {
            project_id: manifest.id,
            workdir: canon,
            linked_dirs,
        }),
    }
}

/// Vincula `workdir` ao projeto de `octryx/projeto.toml` após confirmação humana explícita.
///
/// Rejeita ausência de manifesto e worktrees gerenciados em `<data_dir>/worktrees`.
pub fn bind_project_confirmed(
    workdir: &Path,
    data_dir: &Path,
) -> Result<ResolvedProject, ProjectError> {
    let manifest =
        read_project_manifest(workdir)?.ok_or_else(|| ProjectError::InvalidManifest {
            path: workdir.join(PROJECT_FILE),
            reason: "arquivo ausente".to_string(),
        })?;
    if is_managed_worktree(workdir, data_dir) {
        return Err(ProjectError::ManagedWorktree {
            workdir: canonicalize_dir(workdir).unwrap_or_else(|_| workdir.to_path_buf()),
        });
    }
    let canon = canonicalize_dir(workdir)?;
    let _lock = acquire_registry_lock(data_dir, REGISTRY_LOCK_TIMEOUT)?;
    let mut registry = ProjectRegistry::load(data_dir)?;
    registry.bind_confirmed(&manifest.id, &canon, data_dir)?;
    registry.save(data_dir)?;
    let linked_dirs = registry.linked_dirs(&manifest.id).to_vec();
    Ok(ResolvedProject {
        id: manifest.id,
        workdir: canon,
        managed_worktree: false,
        status: BindingStatus::Linked,
        linked_dirs,
    })
}

fn canonicalize_dir(path: &Path) -> Result<PathBuf, ProjectError> {
    fs::canonicalize(path).map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn strip_trailing_separators(path: &Path) -> PathBuf {
    let cleaned: PathBuf = path.components().collect();
    if cleaned.as_os_str().is_empty() {
        path.to_path_buf()
    } else {
        cleaned
    }
}

fn acquire_registry_lock(data_dir: &Path, timeout: Duration) -> Result<File, ProjectError> {
    let clean_data_dir = strip_trailing_separators(data_dir);
    ensure_data_dir(&clean_data_dir)?;
    let lock_path = registry_lock_path(&clean_data_dir);
    let file = open_lock_file(&lock_path)?;
    let deadline = Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                let now = Instant::now();
                if now >= deadline {
                    return Err(ProjectError::RegistryLockTimeout {
                        path: lock_path,
                        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                    });
                }
                std::thread::sleep(REGISTRY_LOCK_POLL.min(deadline.saturating_duration_since(now)));
            }
            Err(fs::TryLockError::Error(source)) => {
                return Err(ProjectError::Io {
                    path: lock_path,
                    source,
                });
            }
        }
    }
}

fn open_lock_file(path: &Path) -> Result<File, ProjectError> {
    let meta_before = match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ProjectError::Symlink(path.to_path_buf()));
            }
            if !meta.is_file() {
                return Err(ProjectError::InvalidRegistry {
                    path: path.to_path_buf(),
                    reason: "arquivo de trava precisa ser um arquivo regular".to_string(),
                });
            }
            Some(meta)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(source) => {
            return Err(ProjectError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let file = open_private_rw(path).map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let opened_meta = file.metadata().map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !opened_meta.is_file() {
        return Err(ProjectError::Symlink(path.to_path_buf()));
    }
    if let Some(before) = meta_before
        && !same_inode(&before, &opened_meta)
    {
        return Err(ProjectError::Symlink(path.to_path_buf()));
    }
    let meta_after = fs::symlink_metadata(path).map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if meta_after.file_type().is_symlink() || !same_inode(&meta_after, &opened_meta) {
        return Err(ProjectError::Symlink(path.to_path_buf()));
    }
    set_file_private_mode(&file, path, 0o600)?;
    Ok(file)
}

fn ensure_data_dir(data_dir: &Path) -> Result<(), ProjectError> {
    let data_dir = strip_trailing_separators(data_dir);
    match fs::symlink_metadata(&data_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ProjectError::Symlink(data_dir));
            }
            if !meta.is_dir() {
                return Err(ProjectError::InvalidRegistry {
                    path: data_dir,
                    reason: "data_dir precisa ser um diretório".to_string(),
                });
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(&data_dir).map_err(|source| ProjectError::Io {
                path: data_dir.clone(),
                source,
            })?;
            // Confere novamente após criar para garantir que não virou link.
            reject_symlink_if_exists(&data_dir)
        }
        Err(source) => Err(ProjectError::Io {
            path: data_dir,
            source,
        }),
    }
}

fn reject_symlink_if_exists(path: &Path) -> Result<(), ProjectError> {
    let path = strip_trailing_separators(path);
    match fs::symlink_metadata(&path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ProjectError::Symlink(path));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ProjectError::Io { path, source }),
    }
}

fn read_regular_no_symlink(
    path: &Path,
    max_bytes: u64,
    is_manifest: bool,
) -> Result<Option<Vec<u8>>, ProjectError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(ProjectError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    if meta.file_type().is_symlink() {
        return Err(ProjectError::Symlink(path.to_path_buf()));
    }
    if !meta.is_file() {
        return Err(if is_manifest {
            ProjectError::InvalidManifest {
                path: path.to_path_buf(),
                reason: "precisa ser um arquivo regular".to_string(),
            }
        } else {
            ProjectError::InvalidRegistry {
                path: path.to_path_buf(),
                reason: "precisa ser um arquivo regular".to_string(),
            }
        });
    }
    if meta.len() > max_bytes {
        return Err(if is_manifest {
            ProjectError::ManifestTooLarge {
                path: path.to_path_buf(),
                size: meta.len(),
                max: max_bytes,
            }
        } else {
            ProjectError::RegistryTooLarge {
                path: path.to_path_buf(),
                size: meta.len(),
                max: max_bytes,
            }
        });
    }

    let file = File::open(path).map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let opened_meta = file.metadata().map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    if !opened_meta.is_file() || !same_inode(&meta, &opened_meta) {
        return Err(ProjectError::Symlink(path.to_path_buf()));
    }

    let mut bytes = Vec::with_capacity(opened_meta.len().min(max_bytes) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| ProjectError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if bytes.len() as u64 > max_bytes {
        return Err(if is_manifest {
            ProjectError::ManifestTooLarge {
                path: path.to_path_buf(),
                size: bytes.len() as u64,
                max: max_bytes,
            }
        } else {
            ProjectError::RegistryTooLarge {
                path: path.to_path_buf(),
                size: bytes.len() as u64,
                max: max_bytes,
            }
        });
    }
    Ok(Some(bytes))
}

#[cfg(unix)]
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
fn same_inode(_a: &fs::Metadata, _b: &fs::Metadata) -> bool {
    true
}

#[cfg(unix)]
fn open_private_new(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_new(path: &Path) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(unix)]
fn open_private_rw(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_rw(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

#[cfg(unix)]
fn set_private_mode(path: &Path, mode: u32) -> Result<(), ProjectError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|source| ProjectError::Io {
        path: path.to_path_buf(),
        source,
    })
}

#[cfg(not(unix))]
fn set_private_mode(_path: &Path, _mode: u32) -> Result<(), ProjectError> {
    Ok(())
}

#[cfg(unix)]
fn set_file_private_mode(file: &File, path: &Path, mode: u32) -> Result<(), ProjectError> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|source| ProjectError::Io {
            path: path.to_path_buf(),
            source,
        })
}

#[cfg(not(unix))]
fn set_file_private_mode(_file: &File, _path: &Path, _mode: u32) -> Result<(), ProjectError> {
    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut comps: Vec<Component<'_>> = abs.components().collect();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let base = loop {
        let candidate: PathBuf = comps.iter().collect();
        if candidate.as_os_str().is_empty() {
            break PathBuf::new();
        }
        if let Ok(canon) = fs::canonicalize(&candidate) {
            break canon;
        }
        match comps.pop() {
            Some(Component::Normal(name)) => tail.push(name.to_os_string()),
            Some(Component::CurDir) => {}
            Some(Component::ParentDir) => tail.push("..".into()),
            Some(other) => {
                let mut p = PathBuf::new();
                p.push(other);
                break p;
            }
            None => break PathBuf::new(),
        }
    };
    let mut out = base;
    for part in tail.into_iter().rev() {
        if part == ".." {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out
}

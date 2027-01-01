//! Inspeção e remoção segura de worktrees gerenciados (`octryx clean`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use octryx_core::api::{
    CleanApplyParams, CleanApplyResult, CleanListResult, CleanRemovedEntry, CleanWorktreeEntry,
    DiskUsageCategory, RunStatus, SessionInfo, WorktreeRemovedPayload,
};
use octryx_core::{
    EventBuilder, EventId, Participant, RunId, SessionId, SessionRole, Subject, TaskId,
};
use serde_json::Value;

use crate::runs::publish_run_event;
use crate::sessions::{SessionError, SessionService};

/// Pastas de build conhecidas que podem ser ignoradas e apagadas antes de `git worktree remove`.
const KNOWN_BUILD_DIRS: &[&str] = &[
    "target",
    "node_modules",
    "dist",
    "build",
    ".gradle",
    ".next",
    ".venv",
    "__pycache__",
];

const OCTRYX_META_DIR: &str = ".octryx";
const MAX_UNKNOWN_IGNORED_SHOWN: usize = 5;
const RECENT_WITHOUT_SESSION: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone)]
struct LiveSessionSnapshot {
    session_id: SessionId,
    workdir: PathBuf,
    run_id: Option<RunId>,
    task_id: Option<TaskId>,
    exited: bool,
}

#[derive(Debug, Clone)]
struct RunSnapshot {
    run_id: RunId,
    status: RunStatus,
    lead_session_id: SessionId,
    worker_sessions: Vec<SessionId>,
    all_sessions: Vec<SessionId>,
}

struct StateSnapshot {
    /// Pastas git comuns dos projetos em que algum lead trabalhou.
    trusted_repos: Arc<BTreeSet<PathBuf>>,
    projected_sessions: Vec<SessionInfo>,
    live_sessions: Vec<LiveSessionSnapshot>,
    runs: Vec<RunSnapshot>,
}

struct InspectedWorktree {
    entry: CleanWorktreeEntry,
    canon_path: Option<PathBuf>,
}

fn git_cmd(cwd: &Path) -> Command {
    // O worker controla o worktree: o Git do daemon não executa fsmonitor, hook nem filtro dele.
    let mut cmd = crate::git_safe::cmd(cwd);
    cmd.env("LC_ALL", "C");
    cmd
}

fn is_known_build_dir_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|s| KNOWN_BUILD_DIRS.contains(&s))
}

/// Verifica se um caminho relativo retornado por `git ls-files --others --ignored --exclude-standard --directory -z`
/// pertence a uma pasta de build conhecida ou a `.octryx` na raiz do worktree.
fn is_known_ignored_rel_path(raw: &str) -> bool {
    let is_dir = raw.ends_with('/');
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }

    let mut parts = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(name) => parts.push(name),
            Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_)
            | Component::CurDir => {
                return false;
            }
        }
    }
    if parts.is_empty() {
        return false;
    }

    // `.octryx/` só é conhecido na raiz do worktree.
    if parts[0] == OsStr::new(OCTRYX_META_DIR) {
        return is_dir || parts.len() > 1;
    }

    // Para pastas de build conhecidas: se for diretório, qualquer componente pode casar;
    // se for arquivo (ou symlink), algum componente ancestral precisa casar.
    let limit = if is_dir {
        parts.len()
    } else {
        parts.len().saturating_sub(1)
    };
    parts[..limit].iter().any(|p| is_known_build_dir_name(p))
}

/// Confere com `symlink_metadata` que nenhum componente de `rel` dentro de `root` é link simbólico.
fn check_no_symlink_components(root: &Path, rel: &Path) -> Result<(), String> {
    let mut current = root.to_path_buf();
    for comp in rel.components() {
        let Component::Normal(name) = comp else {
            return Err(format!("caminho relativo inválido: {}", rel.display()));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "pasta ignorada conhecida envolve link simbólico: {}",
                        rel.display()
                    ));
                }
            }
            Err(err) => {
                return Err(format!(
                    "erro ao verificar caminho ignorado '{}': {err}",
                    rel.display()
                ));
            }
        }
    }
    Ok(())
}

const DATA_DIR_CATEGORIES: &[&str] = &[
    "worktrees",
    "sessions",
    "database",
    "boards",
    "runs",
    "sandbox",
    "other",
];

fn count_dir_entries(dir: &Path) -> (usize, Option<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => {
            return (
                0,
                Some(format!("erro ao listar '{}': {err}", dir.display())),
            );
        }
    };
    let mut count = 0usize;
    let mut first_err: Option<String> = None;
    for entry in entries {
        match entry {
            Ok(_) => count = count.saturating_add(1),
            Err(err) => {
                first_err.get_or_insert_with(|| format!("erro ao ler '{}': {err}", dir.display()));
            }
        }
    }
    (count, first_err)
}

/// Calcula o uso de disco de `<data_dir>` quebrado por categoria, sem seguir links simbólicos.
fn measure_data_dir_categories(
    data_dir: &Path,
    worktrees_removable_bytes: u64,
) -> (u64, Vec<DiskUsageCategory>, Vec<String>) {
    let mut buckets: BTreeMap<&'static str, (u64, usize)> = DATA_DIR_CATEGORIES
        .iter()
        .map(|&name| (name, (0u64, 0usize)))
        .collect();
    let mut warnings = Vec::new();

    let root_meta = match fs::symlink_metadata(data_dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let categories = build_categories(&buckets, worktrees_removable_bytes);
            return (0, categories, warnings);
        }
        Err(err) => {
            warnings.push(format!(
                "não foi possível ler {}: {err}",
                data_dir.display()
            ));
            let categories = build_categories(&buckets, worktrees_removable_bytes);
            return (0, categories, warnings);
        }
    };

    if root_meta.file_type().is_symlink() {
        warnings.push(format!(
            "{} é um link simbólico; recusando medir seu conteúdo",
            data_dir.display()
        ));
        let categories = build_categories(&buckets, worktrees_removable_bytes);
        return (0, categories, warnings);
    }

    if !root_meta.is_dir() {
        warnings.push(format!("{} não é um diretório", data_dir.display()));
        let categories = build_categories(&buckets, worktrees_removable_bytes);
        return (0, categories, warnings);
    }

    let read_dir = match fs::read_dir(data_dir) {
        Ok(r) => r,
        Err(err) => {
            warnings.push(format!(
                "não foi possível listar {}: {err}",
                data_dir.display()
            ));
            let categories = build_categories(&buckets, worktrees_removable_bytes);
            return (0, categories, warnings);
        }
    };

    let mut entries = Vec::new();
    for entry in read_dir {
        match entry {
            Ok(e) => entries.push((e.file_name().to_string_lossy().into_owned(), e.path())),
            Err(err) => warnings.push(format!(
                "erro ao ler entrada em {}: {err}",
                data_dir.display()
            )),
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in entries {
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => {
                warnings.push(format!(
                    "erro ao ler metadados de '{}': {err}",
                    path.display()
                ));
                continue;
            }
        };

        let ft = meta.file_type();
        if ft.is_symlink() {
            // `scan_worktrees_dir` já emite aviso específico quando `worktrees` é symlink.
            if name != "worktrees" {
                warnings.push(format!(
                    "link simbólico ignorado em {}: {name}",
                    data_dir.display()
                ));
            }
            continue;
        }

        let named_dir_category = match name.as_str() {
            "worktrees" => Some("worktrees"),
            "sessions" => Some("sessions"),
            "boards" => Some("boards"),
            "runs" => Some("runs"),
            "sandbox" => Some("sandbox"),
            _ => None,
        };

        if let Some(cat) = named_dir_category
            && ft.is_dir()
        {
            let (bytes, size_err) = dir_size_no_follow(&path);
            let (items, count_err) = count_dir_entries(&path);
            if let Some(err) = size_err {
                warnings.push(err);
            }
            if let Some(err) = count_err {
                warnings.push(err);
            }
            if let Some(slot) = buckets.get_mut(cat) {
                slot.0 = slot.0.saturating_add(bytes);
                slot.1 = slot.1.saturating_add(items);
            }
            continue;
        }

        let category = if name.starts_with("octryx.db") && ft.is_file() {
            "database"
        } else {
            "other"
        };
        let (bytes, size_err) = dir_size_no_follow(&path);
        if let Some(err) = size_err {
            warnings.push(err);
        }
        if let Some(slot) = buckets.get_mut(category) {
            slot.0 = slot.0.saturating_add(bytes);
            slot.1 = slot.1.saturating_add(1);
        }
    }

    let categories = build_categories(&buckets, worktrees_removable_bytes);
    let data_dir_total_bytes = categories
        .iter()
        .fold(0u64, |acc, c| acc.saturating_add(c.bytes));

    (data_dir_total_bytes, categories, warnings)
}

fn build_categories(
    buckets: &BTreeMap<&'static str, (u64, usize)>,
    worktrees_removable_bytes: u64,
) -> Vec<DiskUsageCategory> {
    DATA_DIR_CATEGORIES
        .iter()
        .map(|&name| {
            let (bytes, items) = buckets.get(name).copied().unwrap_or((0, 0));
            let removable_bytes = if name == "worktrees" {
                worktrees_removable_bytes.min(bytes)
            } else {
                0
            };
            DiskUsageCategory {
                category: name.to_string(),
                bytes,
                items,
                removable_bytes,
            }
        })
        .collect()
}

/// Calcula o tamanho alocado em disco (bytes) sem seguir links simbólicos.
fn dir_size_no_follow(root: &Path) -> (u64, Option<String>) {
    let root_meta = match fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(err) => return (0, Some(format!("erro ao ler metadados: {err}"))),
    };
    if root_meta.file_type().is_symlink() {
        return (0, None);
    }
    if root_meta.is_file() {
        return (allocated_bytes(&root_meta), None);
    }
    if !root_meta.is_dir() {
        return (0, None);
    }

    let mut total = allocated_bytes(&root_meta);
    let mut stack = vec![root.to_path_buf()];
    let mut seen_inodes = HashSet::new();
    let mut first_err: Option<String> = None;

    while let Some(dir) = stack.pop() {
        let children = match fs::read_dir(&dir) {
            Ok(c) => c,
            Err(err) => {
                first_err.get_or_insert_with(|| format!("erro ao ler '{}': {err}", dir.display()));
                continue;
            }
        };
        for child in children {
            let child = match child {
                Ok(c) => c,
                Err(err) => {
                    first_err.get_or_insert_with(|| {
                        format!("erro ao listar '{}': {err}", dir.display())
                    });
                    continue;
                }
            };
            let path = child.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => {
                    first_err.get_or_insert_with(|| {
                        format!("erro ao ler metadados de '{}': {err}", path.display())
                    });
                    continue;
                }
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                total = total.saturating_add(allocated_bytes(&meta));
                stack.push(path);
            } else if ft.is_file() {
                #[cfg(unix)]
                if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                    continue;
                }
                total = total.saturating_add(allocated_bytes(&meta));
            }
        }
    }

    let _ = &mut seen_inodes;
    (total, first_err)
}

#[cfg(unix)]
fn allocated_bytes(meta: &fs::Metadata) -> u64 {
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated_bytes(meta: &fs::Metadata) -> u64 {
    meta.len()
}

fn run_status_pt(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Active => "ativa",
        RunStatus::Pausing => "pausando",
        RunStatus::Paused => "pausada",
        RunStatus::Resuming => "retomando",
        RunStatus::Ending => "encerrando",
        RunStatus::Ended => "encerrada",
    }
}

/// Pasta git comum do repositório que contém `workdir`, lida sem executar o git.
pub(crate) fn common_git_dir(workdir: &Path) -> Option<PathBuf> {
    let marker = workdir
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|marker| fs::symlink_metadata(marker).is_ok())?;
    if marker.is_dir() {
        return fs::canonicalize(marker).ok();
    }
    let contents = fs::read_to_string(&marker).ok()?;
    let target = contents.trim().strip_prefix("gitdir:")?.trim();
    let git_dir = fs::canonicalize(marker.parent()?.join(target)).ok()?;
    match fs::read_to_string(git_dir.join("commondir")) {
        Ok(rel) => fs::canonicalize(git_dir.join(rel.trim())).ok(),
        Err(_) => Some(git_dir),
    }
}

/// Worktree sem sessão registrada e criado há pouco pode ser de um worker que ainda está abrindo.
fn is_recently_created(wt_path: &Path) -> bool {
    fs::symlink_metadata(wt_path.join(".git"))
        .and_then(|meta| meta.modified())
        .is_ok_and(|at| {
            at.elapsed().is_ok_and(|age| age < RECENT_WITHOUT_SESSION) || at.elapsed().is_err()
        })
}

#[derive(Default)]
struct GitInspection {
    repo: Option<PathBuf>,
    registered: bool,
    branch: Option<String>,
    reasons: Vec<String>,
}

/// Verificações do git em um worktree. Bloqueia: rode fora das threads do runtime.
fn inspect_git(path: &Path, canon: &Path, trusted: &BTreeSet<PathBuf>) -> GitInspection {
    let mut out = GitInspection::default();
    let (repo, registered, err) = resolve_registered_worktree(path, canon, trusted);
    out.repo = repo;
    out.registered = registered;
    out.reasons.extend(err);
    if registered && let Some(ref repo_root) = out.repo {
        match read_branch(path) {
            Ok(b) => {
                if !path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|id| b.as_deref() == Some(&format!("octryx/{id}")))
                {
                    out.reasons
                        .push("branch fora do padrão de worktree gerenciado".into());
                }
                out.branch = b;
            }
            Err(err) => out.reasons.push(err),
        }
        check_git_status(path, &mut out.reasons);
        check_git_ignored(path, &mut out.reasons);
        check_git_stash(repo_root, out.branch.as_deref(), &mut out.reasons);
        check_head_is_ancestor_of_main(path, repo_root, &mut out.reasons);
    }
    out
}

fn git_worktree_remove(repo_root: &Path, path: &Path) -> Result<(), String> {
    // `worktree remove` roda `git status` por dentro: os filtros do repositório ficam anulados.
    let out = crate::git_safe::worktree_cmd(repo_root)
        .map_err(|err| format!("git worktree remove não executado: {err}"))?
        .env("LC_ALL", "C")
        .args(["worktree", "remove"])
        .arg(path)
        .output()
        .map_err(|err| format!("erro ao executar git worktree remove: {err}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(format!("git worktree remove falhou: {}", stderr.trim()))
}

// O Git pode recusar a remoção por lock, submódulo ou mudança concorrente.
// Não apagar arquivos por conta própria depois de uma recusa.
fn remove_worktree(
    repo: &Path,
    path: &Path,
    canon: &Path,
    root: &Path,
    approved_sha: Option<&str>,
) -> Result<(), String> {
    if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
        || !fs::canonicalize(path).is_ok_and(|c| c == canon && c.parent() == Some(root))
    {
        return Err("caminho do worktree mudou durante a remoção".into());
    }
    let common = common_git_dir(repo).ok_or("repositório indisponível")?;
    let git = inspect_git(path, canon, &BTreeSet::from([common]));
    if !git.registered || git.repo.as_deref() != Some(repo) || !git.reasons.is_empty() {
        return Err(format!(
            "worktree mudou durante a remoção: {}",
            git.reasons.join(", ")
        ));
    }
    if let Some(sha) = approved_sha {
        // Mesmo arquivos ignorados de build ficam para decisão manual.
        let files = git_cmd(path)
            .args([
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "-z",
            ])
            .output()
            .map_err(|e| e.to_string())?;
        if !files.status.success()
            || files
                .stdout
                .split(|b| *b == 0)
                .any(|f| !matches!(f, b"" | b".octryx/task.json" | b".octryx/feedback.md"))
        {
            return Err("arquivos ignorados exigem limpeza manual".into());
        }
        if crate::cycle::resolve_commit_sha(path, "HEAD").map_err(|err| err.to_string())? != sha {
            return Err("HEAD não corresponde à entrega aprovada".into());
        }
    }
    git_worktree_remove(repo, path)
}

/// Resolve o repositório git dono do linked worktree e confirma registro em `git worktree list`.
/// O arquivo `.git` é gravável pelo worker: o git só roda se o repositório for o de algum lead.
fn resolve_registered_worktree(
    wt_path: &Path,
    wt_canon: &Path,
    trusted: &BTreeSet<PathBuf>,
) -> (Option<PathBuf>, bool, Option<String>) {
    let marker = wt_path.join(".git");
    let marker_meta = match fs::symlink_metadata(&marker) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return (
                None,
                false,
                Some("não é um worktree registrado do git".to_string()),
            );
        }
        Err(err) => {
            return (None, false, Some(format!("erro ao verificar .git: {err}")));
        }
    };
    if marker_meta.file_type().is_symlink() {
        return (
            None,
            false,
            Some("arquivo .git é um link simbólico".to_string()),
        );
    }
    if !marker_meta.is_file() {
        return (
            None,
            false,
            Some("não é um worktree registrado do git".to_string()),
        );
    }

    let contents = match fs::read_to_string(&marker) {
        Ok(c) => c,
        Err(err) => return (None, false, Some(format!("erro ao ler .git: {err}"))),
    };
    let Some(target) = contents.trim().strip_prefix("gitdir:").map(str::trim) else {
        return (
            None,
            false,
            Some("não é um worktree registrado do git (arquivo .git inválido)".to_string()),
        );
    };
    if target.is_empty() {
        return (
            None,
            false,
            Some("não é um worktree registrado do git (gitdir vazio)".to_string()),
        );
    }

    let raw_git_dir = PathBuf::from(target);
    let abs_git_dir = if raw_git_dir.is_absolute() {
        raw_git_dir
    } else {
        wt_path.join(raw_git_dir)
    };

    if let Err(err) = fs::symlink_metadata(&abs_git_dir) {
        let msg = if err.kind() == io::ErrorKind::NotFound {
            format!("repositório git ausente ({})", abs_git_dir.display())
        } else {
            format!("erro ao acessar gitdir '{}': {err}", abs_git_dir.display())
        };
        return (None, false, Some(msg));
    }

    let git_dir_canon = match fs::canonicalize(&abs_git_dir) {
        Ok(p) => p,
        Err(err) => {
            return (
                None,
                false,
                Some(format!(
                    "repositório git ausente ou inacessível ({}): {err}",
                    abs_git_dir.display()
                )),
            );
        }
    };

    let is_linked_wt = git_dir_canon
        .parent()
        .is_some_and(|p| p.file_name().is_some_and(|n| n == "worktrees"));
    if !is_linked_wt {
        return (
            None,
            false,
            Some("não é um worktree registrado do git".to_string()),
        );
    }

    if !fs::read_to_string(git_dir_canon.join("gitdir"))
        .is_ok_and(|back| fs::canonicalize(back.trim()).is_ok_and(|p| p == wt_canon.join(".git")))
    {
        return (
            None,
            false,
            Some("registro git aponta para outro worktree".into()),
        );
    }
    if !matches!(git_dir_canon.join("locked").try_exists(), Ok(false)) {
        return (None, false, Some("worktree bloqueado pelo git".into()));
    }
    let common_dir = match fs::read_to_string(git_dir_canon.join("commondir")) {
        Ok(rel) => {
            let trimmed = rel.trim();
            let p = PathBuf::from(trimmed);
            let joined = if p.is_absolute() {
                p
            } else {
                git_dir_canon.join(p)
            };
            match fs::canonicalize(&joined) {
                Ok(c) => c,
                Err(err) => {
                    return (
                        None,
                        false,
                        Some(format!(
                            "repositório git ausente ({}): {err}",
                            joined.display()
                        )),
                    );
                }
            }
        }
        Err(_) => {
            let Some(parent) = git_dir_canon.parent().and_then(Path::parent) else {
                return (None, false, Some("repositório git ausente".to_string()));
            };
            parent.to_path_buf()
        }
    };

    if !trusted.contains(&common_dir) {
        return (
            None,
            false,
            Some(format!(
                "repositório não pertence a nenhum lead conhecido ({})",
                common_dir.display()
            )),
        );
    }

    let repo_root = if common_dir.file_name().is_some_and(|n| n == ".git") {
        common_dir.parent().unwrap_or(&common_dir).to_path_buf()
    } else {
        common_dir.clone()
    };

    if !repo_root.exists() {
        return (
            Some(repo_root),
            false,
            Some("repositório git ausente".to_string()),
        );
    }

    let out = match git_cmd(&repo_root)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            return (
                Some(repo_root),
                false,
                Some(format!("erro ao consultar worktrees do repositório: {err}")),
            );
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return (
            Some(repo_root),
            false,
            Some(format!("repositório git inválido ou ausente: {stderr}")),
        );
    }

    let registered = out.stdout.split(|b| *b == 0).any(|field| {
        if let Ok(s) = std::str::from_utf8(field)
            && let Some(raw_path) = s.strip_prefix("worktree ")
        {
            fs::canonicalize(raw_path).is_ok_and(|p| p == wt_canon)
        } else {
            false
        }
    });

    if !registered {
        return (
            Some(repo_root),
            false,
            Some("não é um worktree registrado do git".to_string()),
        );
    }

    (Some(repo_root), true, None)
}

fn check_git_status(wt_path: &Path, reasons: &mut Vec<String>) {
    // Sem executar filtros: arquivo com filtro conta como alterado.
    let changes = match crate::git_safe::changes_vs_head(wt_path, None, true, None) {
        Ok(c) => c,
        Err(err) => {
            reasons.push(format!("erro ao verificar git status: {err}"));
            return;
        }
    };
    if !changes.tracked.is_empty() {
        reasons.push("alteração local não commitada".to_string());
    }
    if !changes.untracked.is_empty() {
        reasons.push("arquivo não versionado".to_string());
    }
}

fn check_git_ignored(wt_path: &Path, reasons: &mut Vec<String>) {
    let out = match git_cmd(wt_path)
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
            "-z",
        ])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            reasons.push(format!("erro ao verificar arquivos ignorados: {err}"));
            return;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        reasons.push(format!("erro ao verificar arquivos ignorados: {stderr}"));
        return;
    }

    let mut unknown = Vec::new();

    for field in out.stdout.split(|b| *b == 0) {
        if field.is_empty() {
            continue;
        }
        let Ok(raw) = std::str::from_utf8(field) else {
            unknown.push(String::from_utf8_lossy(field).into_owned());
            continue;
        };
        if is_known_ignored_rel_path(raw) {
            let trimmed = raw.trim_end_matches('/');
            let rel = Path::new(trimmed);
            if let Err(err) = check_no_symlink_components(wt_path, rel) {
                reasons.push(err);
                continue;
            }
        } else {
            unknown.push(raw.to_string());
        }
    }

    if !unknown.is_empty() {
        let preview = unknown
            .iter()
            .take(MAX_UNKNOWN_IGNORED_SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if unknown.len() > MAX_UNKNOWN_IGNORED_SHOWN {
            format!(" (+{})", unknown.len() - MAX_UNKNOWN_IGNORED_SHOWN)
        } else {
            String::new()
        };
        reasons.push(format!("arquivo ignorado desconhecido: {preview}{suffix}"));
    }
}

fn check_git_stash(repo_root: &Path, branch: Option<&str>, reasons: &mut Vec<String>) {
    let out = match git_cmd(repo_root)
        .args(["stash", "list", "--format=%gd%x00%gs"])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            reasons.push(format!("erro ao verificar stash: {err}"));
            return;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        reasons.push(format!("erro ao verificar stash: {stderr}"));
        return;
    }

    let text = String::from_utf8_lossy(&out.stdout);
    let target_branch = branch.unwrap_or("(no branch)");
    let prefix_wip = format!("WIP on {target_branch}: ");
    let prefix_on = format!("On {target_branch}: ");
    let exact_wip = format!("WIP on {target_branch}");
    let exact_on = format!("On {target_branch}");

    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let Some((gd, gs)) = line.split_once('\0') else {
            reasons.push("erro ao interpretar lista de stash".to_string());
            return;
        };
        if gs.starts_with(&prefix_wip)
            || gs.starts_with(&prefix_on)
            || gs == exact_wip
            || gs == exact_on
        {
            if branch.is_some() {
                reasons.push(format!("stash criado na branch {target_branch} ({gd})"));
            } else {
                reasons.push(format!(
                    "stash sem branch associada ({gd}); impossível descartar com segurança"
                ));
            }
            return;
        }
    }
}

fn ref_exists(repo_root: &Path, full_ref: &str) -> Result<bool, String> {
    let out = git_cmd(repo_root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{full_ref}^{{commit}}"),
        ])
        .output()
        .map_err(|err| format!("erro ao verificar ref '{full_ref}': {err}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(format!("erro ao verificar ref '{full_ref}': {stderr}"))
        }
    }
}

fn resolve_main_refs(repo_root: &Path) -> Result<Vec<String>, String> {
    let mut candidates = Vec::new();
    let origin_head = git_cmd(repo_root)
        .args(["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])
        .output()
        .map_err(|err| format!("erro ao consultar origin/HEAD: {err}"))?;
    if origin_head.status.success() {
        let raw = String::from_utf8_lossy(&origin_head.stdout)
            .trim()
            .to_string();
        if let Some(name) = raw.strip_prefix("refs/remotes/origin/")
            && !name.is_empty()
        {
            candidates.push(format!("refs/heads/{name}"));
            candidates.push(format!("refs/remotes/origin/{name}"));
        }
    } else if origin_head.status.code() != Some(1) {
        let stderr = String::from_utf8_lossy(&origin_head.stderr)
            .trim()
            .to_string();
        return Err(format!("erro ao consultar origin/HEAD: {stderr}"));
    }

    if candidates.is_empty() {
        candidates.extend([
            "refs/heads/main".to_string(),
            "refs/remotes/origin/main".to_string(),
            "refs/heads/master".to_string(),
            "refs/remotes/origin/master".to_string(),
        ]);
    }

    let mut existing = Vec::new();
    for full_ref in candidates {
        if ref_exists(repo_root, &full_ref)? {
            existing.push(full_ref);
        }
    }
    Ok(existing)
}

fn check_head_is_ancestor_of_main(wt_path: &Path, repo_root: &Path, reasons: &mut Vec<String>) {
    let head_out = match git_cmd(wt_path)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .output()
    {
        Ok(o) => o,
        Err(err) => {
            reasons.push(format!("erro ao resolver HEAD do worktree: {err}"));
            return;
        }
    };
    if !head_out.status.success() {
        let stderr = String::from_utf8_lossy(&head_out.stderr).trim().to_string();
        reasons.push(format!("erro ao resolver HEAD do worktree: {stderr}"));
        return;
    }
    let wt_head = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

    let main_refs = match resolve_main_refs(repo_root) {
        Ok(refs) => refs,
        Err(err) => {
            reasons.push(err);
            return;
        }
    };
    if main_refs.is_empty() {
        reasons.push("branch principal do repositório não encontrada".to_string());
        return;
    }

    for full_ref in &main_refs {
        let out = match git_cmd(repo_root)
            .args(["merge-base", "--is-ancestor", &wt_head, full_ref])
            .output()
        {
            Ok(o) => o,
            Err(err) => {
                reasons.push(format!(
                    "erro ao verificar ancestralidade em '{full_ref}': {err}"
                ));
                return;
            }
        };
        match out.status.code() {
            Some(0) => return,
            Some(1) => {}
            _ => {
                let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                reasons.push(format!(
                    "erro ao verificar ancestralidade em '{full_ref}': {stderr}"
                ));
                return;
            }
        }
    }

    let labels = main_refs
        .iter()
        .map(|r| {
            r.strip_prefix("refs/heads/")
                .or_else(|| r.strip_prefix("refs/remotes/"))
                .unwrap_or(r)
        })
        .collect::<Vec<_>>()
        .join(", ");
    reasons.push(format!(
        "commit fora da branch principal ({labels}); merge por squash não é detectável com segurança"
    ));
}

fn read_task_id_from_metadata(wt_path: &Path) -> Result<Option<TaskId>, String> {
    let meta_dir = wt_path.join(OCTRYX_META_DIR);
    match fs::symlink_metadata(&meta_dir) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(".octryx é um link simbólico".to_string());
        }
        Ok(m) if !m.is_dir() => return Ok(None),
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("erro ao verificar .octryx: {err}")),
    }

    let task_file = meta_dir.join("task.json");
    match fs::symlink_metadata(&task_file) {
        Ok(m) if m.file_type().is_symlink() => {
            return Err(".octryx/task.json é um link simbólico".to_string());
        }
        Ok(m) if !m.is_file() => return Ok(None),
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("erro ao verificar .octryx/task.json: {err}")),
    }

    let raw = fs::read_to_string(&task_file)
        .map_err(|err| format!("erro ao ler .octryx/task.json: {err}"))?;
    let val: Value =
        serde_json::from_str(&raw).map_err(|err| format!(".octryx/task.json inválido: {err}"))?;
    let id_str = val
        .get("task_id")
        .or_else(|| val.get("id"))
        .and_then(Value::as_str);
    match id_str {
        Some(s) => TaskId::new(s.to_string())
            .map(Some)
            .map_err(|err| format!("task_id inválido em .octryx/task.json: {err}")),
        None => Ok(None),
    }
}

fn sanitize_subject_token(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if sanitized.is_empty() {
        "worktree".to_string()
    } else {
        sanitized
    }
}

fn read_branch(wt_path: &Path) -> Result<Option<String>, String> {
    let out = git_cmd(wt_path)
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .output()
        .map_err(|err| format!("erro ao ler branch do worktree: {err}"))?;
    match out.status.code() {
        Some(0) => {
            let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok((!name.is_empty()).then_some(name))
        }
        Some(1) => Ok(None),
        _ => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(format!("erro ao ler branch do worktree: {stderr}"))
        }
    }
}

impl SessionService {
    async fn capture_clean_snapshot(&self) -> Result<StateSnapshot, SessionError> {
        self.ensure_runs_loaded().await?;
        let projected_sessions = self.inner.bus.list_sessions(true).await?;
        let live_sessions = {
            let entries = self.inner.entries.read().expect("entries rwlock poisoned");
            entries
                .values()
                .map(|entry| {
                    let info = entry.snapshot_info();
                    LiveSessionSnapshot {
                        session_id: entry.id.clone(),
                        workdir: info.workdir,
                        run_id: entry.run_id.clone(),
                        task_id: info.task_id,
                        exited: entry.is_exited(),
                    }
                })
                .collect()
        };
        let runs = {
            let runs = self.inner.runs.read().expect("runs rwlock poisoned");
            runs.values()
                .map(|r| RunSnapshot {
                    run_id: r.run_id.clone(),
                    status: r.status,
                    lead_session_id: r.lead_session_id.clone(),
                    worker_sessions: r.worker_sessions.clone(),
                    all_sessions: r.all_sessions.clone(),
                })
                .collect()
        };
        let worktrees_root = fs::canonicalize(self.inner.data_dir.join("worktrees")).ok();
        let trusted_repos = projected_sessions
            .iter()
            .filter(|info| info.role == SessionRole::Lead)
            .filter_map(|info| fs::canonicalize(&info.workdir).ok())
            .filter(|dir| {
                !worktrees_root
                    .as_ref()
                    .is_some_and(|root| dir.starts_with(root))
            })
            .collect::<BTreeSet<_>>()
            .iter()
            .filter_map(|dir| common_git_dir(dir))
            .collect();
        Ok(StateSnapshot {
            trusted_repos: Arc::new(trusted_repos),
            projected_sessions,
            live_sessions,
            runs,
        })
    }

    async fn inspect_worktree(
        &self,
        name: String,
        path: PathBuf,
        worktrees_root_canon: &Path,
        snapshot: &StateSnapshot,
    ) -> InspectedWorktree {
        let mut reasons = Vec::new();
        let mut repo: Option<PathBuf> = None;
        let mut branch: Option<String> = None;
        let mut git_registered = false;
        let mut canon_path: Option<PathBuf> = None;

        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(err) => {
                reasons.push(format!("erro ao ler metadados: {err}"));
                return InspectedWorktree {
                    entry: CleanWorktreeEntry {
                        name,
                        path,
                        size_bytes: 0,
                        repo: None,
                        branch: None,
                        session_id: None,
                        session_active: false,
                        run_id: None,
                        run_status: None,
                        task_id: None,
                        task_status: None,
                        git_registered: false,
                        removable: false,
                        reasons,
                    },
                    canon_path: None,
                };
            }
        };

        let ft = meta.file_type();
        if ft.is_symlink() {
            reasons.push("link simbólico na raiz do worktree".to_string());
            return InspectedWorktree {
                entry: CleanWorktreeEntry {
                    name,
                    path,
                    size_bytes: 0,
                    repo: None,
                    branch: None,
                    session_id: None,
                    session_active: false,
                    run_id: None,
                    run_status: None,
                    task_id: None,
                    task_status: None,
                    git_registered: false,
                    removable: false,
                    reasons,
                },
                canon_path: None,
            };
        }

        if !ft.is_dir() {
            let sz = if ft.is_file() {
                allocated_bytes(&meta)
            } else {
                0
            };
            reasons.push("não é um diretório de worktree".to_string());
            return InspectedWorktree {
                entry: CleanWorktreeEntry {
                    name,
                    path,
                    size_bytes: sz,
                    repo: None,
                    branch: None,
                    session_id: None,
                    session_active: false,
                    run_id: None,
                    run_status: None,
                    task_id: None,
                    task_status: None,
                    git_registered: false,
                    removable: false,
                    reasons,
                },
                canon_path: None,
            };
        }

        match fs::canonicalize(&path) {
            Ok(canon) => {
                if canon.parent() != Some(worktrees_root_canon) {
                    reasons.push("caminho resolvido fora de <data_dir>/worktrees".to_string());
                } else {
                    canon_path = Some(canon);
                }
            }
            Err(err) => {
                reasons.push(format!("erro ao resolver caminho do worktree: {err}"));
            }
        }

        let size_path = path.clone();
        let (size_bytes, size_err) =
            tokio::task::spawn_blocking(move || dir_size_no_follow(&size_path))
                .await
                .unwrap_or_else(|err| (0, Some(format!("erro ao medir o worktree: {err}"))));
        if let Some(err) = size_err {
            reasons.push(err);
        }

        // Associa sessões (projeção + vivas), tasks e runs.
        let mut session_ids: BTreeSet<SessionId> = BTreeSet::new();
        let mut task_ids: BTreeSet<TaskId> = BTreeSet::new();
        let mut run_ids_hint: BTreeSet<RunId> = BTreeSet::new();
        let mut latest_session: Option<&SessionInfo> = None;
        let mut session_active = false;
        let mut active_sids: BTreeSet<SessionId> = BTreeSet::new();

        let live_by_id: BTreeMap<&SessionId, &LiveSessionSnapshot> = snapshot
            .live_sessions
            .iter()
            .map(|s| (&s.session_id, s))
            .collect();

        for info in &snapshot.projected_sessions {
            let matches_name = info.session_id.as_str() == name;
            let matches_path = canon_path.as_ref().is_some_and(|canon| {
                fs::canonicalize(&info.workdir).is_ok_and(|wd| wd.starts_with(canon))
            });
            if !(matches_name || matches_path) {
                continue;
            }
            session_ids.insert(info.session_id.clone());
            if let Some(ref tid) = info.task_id {
                task_ids.insert(tid.clone());
            }
            if let Some(live) = live_by_id.get(&info.session_id) {
                if let Some(ref rid) = live.run_id {
                    run_ids_hint.insert(rid.clone());
                }
                if !live.exited {
                    session_active = true;
                    active_sids.insert(info.session_id.clone());
                }
            } else if !info.state.is_exited() {
                session_active = true;
                active_sids.insert(info.session_id.clone());
            }
            if latest_session.is_none_or(|prev| info.started_at >= prev.started_at) {
                latest_session = Some(info);
            }
        }

        for live in &snapshot.live_sessions {
            let matches_name = live.session_id.as_str() == name;
            let matches_path = canon_path.as_ref().is_some_and(|canon| {
                fs::canonicalize(&live.workdir).is_ok_and(|wd| wd.starts_with(canon))
            });
            if !(matches_name || matches_path) {
                continue;
            }
            session_ids.insert(live.session_id.clone());
            if let Some(ref tid) = live.task_id {
                task_ids.insert(tid.clone());
            }
            if let Some(ref rid) = live.run_id {
                run_ids_hint.insert(rid.clone());
            }
            if !live.exited {
                session_active = true;
                active_sids.insert(live.session_id.clone());
            }
        }

        for sid in &active_sids {
            reasons.push(format!("sessão ativa ({sid})"));
        }

        // Fallback: lê task_id de `.octryx/task.json` se existir.
        match read_task_id_from_metadata(&path) {
            Ok(Some(tid)) => {
                task_ids.insert(tid);
            }
            Ok(None) => {}
            Err(err) => {
                reasons.push(err);
            }
        }

        // Verifica tasks associadas.
        let mut display_task_id: Option<TaskId> = None;
        let mut display_task_status: Option<String> = None;
        for tid in &task_ids {
            match self.inner.bus.get_task_state(tid).await {
                Ok(Some(st)) => {
                    let status_str = serde_json::to_value(st.status)
                        .ok()
                        .and_then(|v| v.as_str().map(ToString::to_string))
                        .unwrap_or_else(|| format!("{:?}", st.status));
                    if let Some(ref rid) = st.run_id {
                        run_ids_hint.insert(rid.clone());
                    }
                    if display_task_id.is_none() || !st.status.is_terminal() {
                        display_task_id = Some(tid.clone());
                        display_task_status = Some(status_str.clone());
                    }
                    if !st.status.is_terminal() {
                        reasons.push(format!("task não terminal ({tid}: {status_str})"));
                    }
                }
                Ok(None) => {
                    if display_task_id.is_none() {
                        display_task_id = Some(tid.clone());
                        display_task_status = None;
                    }
                }
                Err(err) => {
                    if display_task_id.is_none() {
                        display_task_id = Some(tid.clone());
                    }
                    reasons.push(format!("erro ao consultar task {tid}: {err}"));
                }
            }
        }

        // Verifica runs associadas.
        let mut display_run_id: Option<RunId> = None;
        let mut display_run_status: Option<RunStatus> = None;
        for run in &snapshot.runs {
            let linked_by_session = session_ids.iter().any(|sid| {
                run.lead_session_id == *sid
                    || run.worker_sessions.contains(sid)
                    || run.all_sessions.contains(sid)
            });
            let linked_by_hint = run_ids_hint.contains(&run.run_id);
            if !(linked_by_session || linked_by_hint) {
                continue;
            }
            if display_run_id.is_none() || run.status != RunStatus::Ended {
                display_run_id = Some(run.run_id.clone());
                display_run_status = Some(run.status);
            }
            if run.status != RunStatus::Ended {
                reasons.push(format!(
                    "run {} ({})",
                    run_status_pt(run.status),
                    run.run_id
                ));
            }
        }

        // Verificações git (só se o caminho resolvido estiver dentro de `<data_dir>/worktrees`).
        if let Some(ref canon) = canon_path {
            let (git_path, git_canon) = (path.clone(), canon.clone());
            let trusted = Arc::clone(&snapshot.trusted_repos);
            match tokio::task::spawn_blocking(move || inspect_git(&git_path, &git_canon, &trusted))
                .await
            {
                Ok(git) => {
                    repo = git.repo;
                    git_registered = git.registered;
                    branch = git.branch;
                    reasons.extend(git.reasons);
                }
                Err(err) => reasons.push(format!("erro ao inspecionar o git: {err}")),
            }
        }
        if session_ids.is_empty() && is_recently_created(&path) {
            reasons.push("criado há menos de 1 hora e sem sessão registrada".to_string());
        }

        let display_session_id = latest_session
            .map(|s| s.session_id.clone())
            .or_else(|| session_ids.iter().next_back().cloned());

        let removable = reasons.is_empty() && git_registered && repo.is_some();

        InspectedWorktree {
            entry: CleanWorktreeEntry {
                name,
                path,
                size_bytes,
                repo,
                branch,
                session_id: display_session_id,
                session_active,
                run_id: display_run_id,
                run_status: display_run_status,
                task_id: display_task_id,
                task_status: display_task_status,
                git_registered,
                removable,
                reasons,
            },
            canon_path,
        }
    }

    async fn scan_worktrees_dir(
        &self,
        filter_names: Option<&BTreeSet<String>>,
    ) -> Result<
        (
            PathBuf,
            Option<PathBuf>,
            Vec<(String, PathBuf)>,
            Vec<String>,
        ),
        SessionError,
    > {
        let worktrees_dir = self.inner.data_dir.join("worktrees");
        let mut warnings = Vec::new();

        let root_meta = match fs::symlink_metadata(&worktrees_dir) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok((worktrees_dir, None, Vec::new(), warnings));
            }
            Err(err) => {
                warnings.push(format!(
                    "não foi possível ler {}: {err}",
                    worktrees_dir.display()
                ));
                return Ok((worktrees_dir, None, Vec::new(), warnings));
            }
        };
        if root_meta.file_type().is_symlink() {
            warnings.push(format!(
                "{} é um link simbólico; recusando operar sobre ele",
                worktrees_dir.display()
            ));
            return Ok((worktrees_dir, None, Vec::new(), warnings));
        }
        if !root_meta.is_dir() {
            warnings.push(format!("{} não é um diretório", worktrees_dir.display()));
            return Ok((worktrees_dir, None, Vec::new(), warnings));
        }

        let root_canon = match fs::canonicalize(&worktrees_dir) {
            Ok(c) => c,
            Err(err) => {
                warnings.push(format!(
                    "não foi possível resolver {}: {err}",
                    worktrees_dir.display()
                ));
                return Ok((worktrees_dir, None, Vec::new(), warnings));
            }
        };

        let mut items = Vec::new();
        let read_dir = match fs::read_dir(&worktrees_dir) {
            Ok(r) => r,
            Err(err) => {
                warnings.push(format!(
                    "não foi possível listar {}: {err}",
                    worktrees_dir.display()
                ));
                return Ok((worktrees_dir, Some(root_canon), Vec::new(), warnings));
            }
        };
        for entry in read_dir {
            match entry {
                Ok(e) => {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if let Some(allowed) = filter_names
                        && !allowed.contains(&name)
                    {
                        continue;
                    }
                    items.push((name, e.path()));
                }
                Err(err) => warnings.push(format!("erro ao ler entrada em worktrees: {err}")),
            }
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));

        Ok((worktrees_dir, Some(root_canon), items, warnings))
    }

    async fn publish_worktree_removed(
        &self,
        removed: &CleanRemovedEntry,
        task_id: Option<&TaskId>,
    ) -> Result<(), SessionError> {
        let payload = WorktreeRemovedPayload {
            name: removed.name.clone(),
            path: removed.path.clone(),
            repo: removed.repo.clone(),
            branch: removed.branch.clone(),
            session_id: removed.session_id.clone(),
            run_id: removed.run_id.clone(),
            task_id: task_id.cloned(),
            size_bytes: removed.size_bytes,
        };
        let now = self.inner.clock.now();
        if let Some(ref run_id) = removed.run_id {
            publish_run_event(
                self.inner.bus.as_ref(),
                run_id,
                "worktree_removed",
                now,
                &payload,
            )
            .await?;
        } else {
            let token = sanitize_subject_token(&removed.name);
            let subject = Subject::parse(&format!("worktrees.{token}.worktree_removed"))
                .map_err(|err| octryx_bus::BusError::InvalidEvent(err.to_string()))?;
            let payload_val =
                serde_json::to_value(&payload).map_err(octryx_bus::BusError::Serialization)?;
            let mut builder = EventBuilder::new(subject, "worktree_removed").payload(payload_val);
            if let Some(tid) = task_id {
                builder = builder.task_id(tid.clone());
            }
            let event = builder.build_with_source(Participant::Core, EventId::new(), now);
            self.inner.bus.publish(event).await?;
        }
        Ok(())
    }

    /// Lista todos os itens em `<data_dir>/worktrees` e o uso de disco por categoria sem alterar nada.
    pub async fn clean_list(&self) -> Result<CleanListResult, SessionError> {
        let (worktrees_dir, root_canon, items, mut warnings) =
            self.scan_worktrees_dir(None).await?;
        let mut entries = Vec::with_capacity(items.len());
        let mut total_bytes = 0u64;
        let mut removable_bytes = 0u64;

        if let Some(root_canon) = root_canon {
            let snapshot = self.capture_clean_snapshot().await?;
            for (name, path) in items {
                let inspected = self
                    .inspect_worktree(name, path, &root_canon, &snapshot)
                    .await;
                total_bytes = total_bytes.saturating_add(inspected.entry.size_bytes);
                if inspected.entry.removable {
                    removable_bytes = removable_bytes.saturating_add(inspected.entry.size_bytes);
                }
                entries.push(inspected.entry);
            }
        }

        let data_dir = self.inner.data_dir.clone();
        let (data_dir_total_bytes, categories, disk_warnings) =
            tokio::task::spawn_blocking(move || {
                measure_data_dir_categories(&data_dir, removable_bytes)
            })
            .await
            .unwrap_or_else(|err| {
                (
                    0,
                    DATA_DIR_CATEGORIES
                        .iter()
                        .map(|&name| DiskUsageCategory {
                            category: name.to_string(),
                            bytes: 0,
                            items: 0,
                            removable_bytes: 0,
                        })
                        .collect(),
                    vec![format!("erro ao medir uso de disco: {err}")],
                )
            });
        warnings.extend(disk_warnings);

        Ok(CleanListResult {
            worktrees_dir,
            total_bytes,
            removable_bytes,
            entries,
            warnings,
            data_dir_total_bytes,
            categories,
        })
    }

    /// Remove apenas os worktrees liberados, revalidando tudo imediatamente antes de remover cada um.
    pub async fn clean_apply(
        &self,
        params: CleanApplyParams,
    ) -> Result<CleanApplyResult, SessionError> {
        self.clean_selected(params, None).await
    }

    async fn approved_delivery(
        &self,
        run: &RunId,
        entry: &CleanWorktreeEntry,
        canon: &Path,
        snapshot: &StateSnapshot,
    ) -> Result<String, String> {
        let owner = snapshot.projected_sessions.iter().find(|s| {
            s.session_id.as_str() == entry.name
                && s.role == SessionRole::Worker
                && s.state.is_exited()
                && fs::canonicalize(&s.workdir).is_ok_and(|p| p == canon)
        });
        let id = owner
            .and_then(|s| s.task_id.as_ref())
            .ok_or("worktree sem tarefa do worker original")?;
        if entry.run_id.as_ref() != Some(run)
            || entry.run_status != Some(RunStatus::Ended)
            || entry.task_id.as_ref() != Some(id)
            || !self
                .inner
                .bus
                .get_task_state(id)
                .await
                .map_err(|e| e.to_string())?
                .is_some_and(|t| {
                    t.run_id.as_ref() == Some(run)
                        && t.status == octryx_core::TaskStatus::Approved
                        && t.base_commit.is_some()
                        && t.assignee == Some(Participant::Agent(entry.name.clone()))
                })
        {
            return Err("entrega da execução não confirmada".into());
        }
        let core = crate::CoreService::with_clock(self.inner.bus.clone(), self.inner.clock.clone());
        let events = core.list_task_events(id).await.map_err(|e| e.to_string())?;
        events
            .iter()
            .rev()
            .find(|e| e.event_type == "submitted" && e.source == Participant::Core)
            .and_then(|e| e.payload["commit"].as_str())
            .filter(|sha| crate::github::verified_submission(&events, run, id, sha, true))
            .map(str::to_owned)
            .ok_or_else(|| "entrega sem checks e aprovação para o mesmo commit".into())
    }

    pub(crate) async fn clean_delivered(
        &self,
        run: &RunId,
        workers: &[SessionId],
    ) -> Result<CleanApplyResult, SessionError> {
        let candidates = workers.iter().map(ToString::to_string).collect();
        self.clean_selected(
            CleanApplyParams {
                candidates: Some(candidates),
            },
            Some(run),
        )
        .await
    }

    async fn clean_selected(
        &self,
        params: CleanApplyParams,
        ended: Option<&RunId>,
    ) -> Result<CleanApplyResult, SessionError> {
        let filter_names: Option<BTreeSet<String>> =
            params.candidates.map(|list| list.into_iter().collect());

        let (_, root_canon, items, mut warnings) =
            self.scan_worktrees_dir(filter_names.as_ref()).await?;
        let Some(root_canon) = root_canon else {
            return Ok(CleanApplyResult {
                removed: Vec::new(),
                kept: Vec::new(),
                freed_bytes: 0,
                warnings,
            });
        };

        let mut removed = Vec::new();
        let mut kept = Vec::new();
        let mut freed_bytes = 0u64;

        for (name, path) in items {
            let guard = Arc::clone(&self.inner.worktree_gate).write_owned().await;
            if !path.try_exists().unwrap_or(true) {
                continue;
            }
            // Revalida tudo imediatamente antes de remover este worktree.
            let snapshot = self.capture_clean_snapshot().await?;
            let mut inspected = self
                .inspect_worktree(name.clone(), path.clone(), &root_canon, &snapshot)
                .await;

            if !inspected.entry.removable {
                kept.push(inspected.entry);
                continue;
            }
            let Some(repo_root) = inspected.entry.repo.clone() else {
                inspected.entry.removable = false;
                inspected
                    .entry
                    .reasons
                    .push("repositório git não identificado".to_string());
                kept.push(inspected.entry);
                continue;
            };
            let Some(wt_canon) = inspected.canon_path.clone() else {
                inspected.entry.removable = false;
                inspected
                    .entry
                    .reasons
                    .push("caminho resolvido inválido".to_string());
                kept.push(inspected.entry);
                continue;
            };

            let approved_sha = if let Some(run) = ended {
                match self
                    .approved_delivery(run, &inspected.entry, &wt_canon, &snapshot)
                    .await
                {
                    Ok(sha) => Some(sha),
                    Err(reason) => {
                        inspected.entry.removable = false;
                        inspected.entry.reasons.push(reason);
                        kept.push(inspected.entry);
                        continue;
                    }
                }
            } else {
                None
            };
            let (repo_arg, root_arg) = (repo_root.clone(), root_canon.clone());
            let remove_ok = tokio::task::spawn_blocking(move || {
                // Mesmo se o cliente desconectar, manter a exclusão até o Git terminar.
                let _guard = guard;
                remove_worktree(
                    &repo_arg,
                    &path,
                    &wt_canon,
                    &root_arg,
                    approved_sha.as_deref(),
                )
            })
            .await
            .unwrap_or_else(|err| Err(format!("erro ao remover o worktree: {err}")));

            if let Err(err) = remove_ok {
                inspected.entry.removable = false;
                inspected.entry.reasons.push(err);
                kept.push(inspected.entry);
                continue;
            }

            let entry_removed = CleanRemovedEntry {
                name: inspected.entry.name,
                path: inspected.entry.path,
                repo: repo_root,
                branch: inspected.entry.branch,
                session_id: inspected.entry.session_id,
                run_id: inspected.entry.run_id,
                size_bytes: inspected.entry.size_bytes,
            };
            freed_bytes = freed_bytes.saturating_add(entry_removed.size_bytes);
            if let Err(err) = self
                .publish_worktree_removed(&entry_removed, inspected.entry.task_id.as_ref())
                .await
            {
                warnings.push(format!(
                    "worktree '{}' removido, mas falhou ao publicar evento: {err}",
                    entry_removed.name
                ));
            }
            removed.push(entry_removed);
        }

        Ok(CleanApplyResult {
            removed,
            kept,
            freed_bytes,
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ignored_paths_allow_only_expected_dirs_and_octryx() {
        assert!(is_known_ignored_rel_path("target/"));
        assert!(is_known_ignored_rel_path("crates/app/target/"));
        assert!(is_known_ignored_rel_path("target/debug/bin"));
        assert!(is_known_ignored_rel_path("node_modules/"));
        assert!(is_known_ignored_rel_path("web/node_modules/"));
        assert!(is_known_ignored_rel_path("dist/"));
        assert!(is_known_ignored_rel_path("build/"));
        assert!(is_known_ignored_rel_path(".gradle/"));
        assert!(is_known_ignored_rel_path(".next/"));
        assert!(is_known_ignored_rel_path(".venv/"));
        assert!(is_known_ignored_rel_path("__pycache__/"));
        assert!(is_known_ignored_rel_path(".octryx/"));
        assert!(is_known_ignored_rel_path(".octryx/task.json"));

        // Desconhecidos ou perigosos devem ser recusados.
        assert!(!is_known_ignored_rel_path(".env"));
        assert!(!is_known_ignored_rel_path("sub/.env"));
        assert!(!is_known_ignored_rel_path("build"));
        assert!(!is_known_ignored_rel_path("target"));
        assert!(!is_known_ignored_rel_path(".octryx"));
        assert!(!is_known_ignored_rel_path("sub/.octryx/"));
        assert!(!is_known_ignored_rel_path("../target/"));
        assert!(!is_known_ignored_rel_path("/target/"));
        assert!(!is_known_ignored_rel_path("logs/debug.log"));
    }

    #[test]
    fn check_git_status_aceita_conversao_de_fim_de_linha_sem_alteracao() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        fs::write(repo.join("x.bat"), "linha\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "i"]);
        fs::write(repo.join(".gitattributes"), "*.bat text eol=crlf\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "eol"]);
        fs::remove_file(repo.join("x.bat")).unwrap();
        git(&["checkout", "-q", "--", "x.bat"]);
        assert_eq!(fs::read(repo.join("x.bat")).unwrap(), b"linha\r\n");

        let mut reasons = Vec::new();
        check_git_status(repo, &mut reasons);
        assert!(reasons.is_empty(), "{reasons:?}");
        fs::write(repo.join("x.bat"), "outra\r\n").unwrap();
        check_git_status(repo, &mut reasons);
        assert_eq!(reasons, ["alteração local não commitada"]);
    }
}

//! Validação de escopo (`allowed_paths`) com `globset` (J3).

use std::path::Path;
use std::process::Command;

use globset::{Glob, GlobSetBuilder};

use crate::error::ChecksError;
use crate::hash::validate_git_ref;

/// Lista os arquivos alterados entre `base_ref` e `commit` via `git diff --name-only`.
pub fn changed_files(
    workdir: &Path,
    base_ref: &str,
    commit: &str,
) -> Result<Vec<String>, ChecksError> {
    validate_git_ref("base_ref", base_ref)?;
    validate_git_ref("commit", commit)?;
    let range = format!("{base_ref}..{commit}");
    let out = Command::new("git")
        .args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            &range,
        ])
        .current_dir(workdir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|source| ChecksError::SpawnFailed {
            command: format!("git diff --name-only {range}"),
            source,
        })?;
    if !out.status.success() {
        return Err(ChecksError::GitFailed {
            args: format!("diff --name-only {range}"),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect())
}

/// Retorna os arquivos em `files` que NÃO casam com nenhum padrão de `allowed_paths`.
pub fn validate_scope(
    files: &[String],
    allowed_paths: &[String],
) -> Result<Vec<String>, ChecksError> {
    let mut builder = GlobSetBuilder::new();
    for pattern in allowed_paths {
        let glob = Glob::new(pattern).map_err(|source| ChecksError::InvalidGlob {
            pattern: pattern.clone(),
            source,
        })?;
        builder.add(glob);
    }
    let set = builder.build().map_err(|source| ChecksError::InvalidGlob {
        pattern: allowed_paths.join(", "),
        source,
    })?;

    Ok(files
        .iter()
        .filter(|path| !set.is_match(path.as_str()))
        .cloned()
        .collect())
}

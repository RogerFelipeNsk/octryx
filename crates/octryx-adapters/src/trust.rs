//! Leitura e remoção pontual de entradas de confiança em configs de harness (D27).
//!
//! Os testes passam [`crate::TrustEntry::config_file`] apontando para **cópias
//! temporárias**. A produção usa os arquivos globais devolvidos por
//! [`crate::Adapter::trust_entries`].

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::adapter::TrustEntry;
use crate::error::AdapterError;

/// Caminhos lógicos e canônicos do `workdir` (e o principal, se for worktree ligado).
#[must_use]
pub fn workdir_keys(workdir: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    push_unique(&mut keys, workdir.display().to_string());
    if let Ok(resolved) = fs::canonicalize(workdir) {
        push_unique(&mut keys, resolved.display().to_string());
    }
    if let Some(main) = linked_worktree_main(workdir) {
        push_unique(&mut keys, main.display().to_string());
        if let Ok(resolved) = fs::canonicalize(&main) {
            push_unique(&mut keys, resolved.display().to_string());
        }
    }
    keys
}

fn push_unique(keys: &mut Vec<String>, key: String) {
    if !keys.iter().any(|item| item == &key) {
        keys.push(key);
    }
}

/// Se `workdir/.git` é um arquivo `gitdir:`, devolve o caminho apontado.
fn linked_worktree_gitdir(workdir: &Path) -> Option<PathBuf> {
    let git = workdir.join(".git");
    let text = fs::read_to_string(&git).ok()?;
    let line = text.lines().next()?;
    let gitdir = line.strip_prefix("gitdir:")?.trim();
    let gitdir = if Path::new(gitdir).is_absolute() {
        PathBuf::from(gitdir)
    } else {
        workdir.join(gitdir)
    };
    Some(gitdir)
}

/// Se `workdir/.git` é um arquivo `gitdir:`, devolve o checkout principal.
fn linked_worktree_main(workdir: &Path) -> Option<PathBuf> {
    let gitdir = linked_worktree_gitdir(workdir)?;
    // `<repo>/.git/worktrees/<nome>` → `<repo>`
    let worktrees = gitdir.parent()?;
    if worktrees.file_name()?.to_str()? != "worktrees" {
        return None;
    }
    let git_common = worktrees.parent()?;
    git_common.parent().map(Path::to_path_buf)
}

/// Diretório git comum do `workdir` (`<repo>/.git` num worktree ligado).
#[must_use]
pub(crate) fn git_common_dir(workdir: &Path) -> Option<PathBuf> {
    let git = workdir.join(".git");
    if git.is_dir() {
        return Some(git);
    }
    let gitdir = linked_worktree_gitdir(workdir)?;
    let worktrees = gitdir.parent()?;
    if worktrees.file_name()?.to_str()? == "worktrees" {
        return worktrees.parent().map(Path::to_path_buf);
    }
    Some(gitdir)
}

fn push_path_keys(keys: &mut Vec<String>, path: &Path) {
    push_unique(keys, path.display().to_string());
    if let Ok(resolved) = fs::canonicalize(path) {
        push_unique(keys, resolved.display().to_string());
    }
}

/// Raízes graváveis para o sandbox do Codex num worktree ligado: o git-common-dir
/// (`<repo>/.git`) e o git-dir da worktree (`<repo>/.git/worktrees/<nome>`), onde
/// o `git add` cria `index.lock`. Formas lógica e canônica.
#[must_use]
pub(crate) fn git_writable_root_keys(workdir: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(common) = git_common_dir(workdir) {
        push_path_keys(&mut keys, &common);
    }
    if let Some(gitdir) = linked_worktree_gitdir(workdir) {
        push_path_keys(&mut keys, &gitdir);
    }
    keys
}

/// `~/<rel>` (ou `/Users/example/<rel>` se `HOME` faltar).
#[must_use]
pub fn home_join(rel: &str) -> PathBuf {
    let home = std::env::var_os("HOME").unwrap_or_else(|| "/Users/example".into());
    PathBuf::from(home).join(rel)
}

/// Entradas `TrustEntry` com o mesmo arquivo e as chaves de [`workdir_keys`].
#[must_use]
pub fn entries_for(config_file: PathBuf, workdir: &Path) -> Vec<TrustEntry> {
    workdir_keys(workdir)
        .into_iter()
        .map(|key| TrustEntry {
            config_file: config_file.clone(),
            key,
        })
        .collect()
}

/// `projects.<key>.hasTrustDialogAccepted` em um JSON estilo `~/.claude.json`.
pub fn claude_trust_exists(entry: &TrustEntry) -> Result<bool, AdapterError> {
    let Some(root) = read_json(&entry.config_file)? else {
        return Ok(false);
    };
    Ok(root
        .get("projects")
        .and_then(Value::as_object)
        .and_then(|projects| projects.get(&entry.key))
        .and_then(Value::as_object)
        .and_then(|project| project.get("hasTrustDialogAccepted"))
        .and_then(Value::as_bool)
        == Some(true))
}

/// Remove só `hasTrustDialogAccepted` daquele projeto; apaga o projeto se ficar vazio.
pub fn claude_forget_trust(entry: &TrustEntry) -> Result<(), AdapterError> {
    let Some(mut root) = read_json(&entry.config_file)? else {
        return Ok(());
    };
    let Some(projects) = root.get_mut("projects").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let empty = match projects.get_mut(&entry.key).and_then(Value::as_object_mut) {
        Some(project) => {
            project.remove("hasTrustDialogAccepted");
            project.is_empty()
        }
        None => return Ok(()),
    };
    if empty {
        projects.remove(&entry.key);
    }
    write_json(&entry.config_file, &root)
}

/// `trustedWorkspaces` contém `entry.key` no JSON do CLI `agy`.
pub fn agy_trust_exists(entry: &TrustEntry) -> Result<bool, AdapterError> {
    let Some(root) = read_json(&entry.config_file)? else {
        return Ok(false);
    };
    Ok(root
        .get("trustedWorkspaces")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items
                .iter()
                .any(|item| item.as_str() == Some(entry.key.as_str()))
        }))
}

/// Tira só aquele caminho de `trustedWorkspaces`.
pub fn agy_forget_trust(entry: &TrustEntry) -> Result<(), AdapterError> {
    let Some(mut root) = read_json(&entry.config_file)? else {
        return Ok(());
    };
    let Some(items) = root
        .get_mut("trustedWorkspaces")
        .and_then(Value::as_array_mut)
    else {
        return Ok(());
    };
    items.retain(|item| item.as_str() != Some(entry.key.as_str()));
    write_json(&entry.config_file, &root)
}

/// `[projects."<key>"]` com `trust_level` no TOML do Codex.
pub fn codex_trust_exists(entry: &TrustEntry) -> Result<bool, AdapterError> {
    let Some(text) = read_text(&entry.config_file)? else {
        return Ok(false);
    };
    Ok(codex_section_has_trust(&text, &entry.key))
}

/// Remove `trust_level` da seção; se a seção ficar vazia, remove a seção.
pub fn codex_forget_trust(entry: &TrustEntry) -> Result<(), AdapterError> {
    let Some(text) = read_text(&entry.config_file)? else {
        return Ok(());
    };
    let updated = strip_codex_trust(&text, &entry.key);
    if updated == text {
        return Ok(());
    }
    fs::write(&entry.config_file, updated)?;
    Ok(())
}

fn read_text(path: &Path) -> Result<Option<String>, AdapterError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn read_json(path: &Path) -> Result<Option<Value>, AdapterError> {
    let Some(text) = read_text(path)? else {
        return Ok(None);
    };
    let value = serde_json::from_str(&text).map_err(|err| AdapterError::InvalidAdapter {
        reason: format!("JSON inválido em {}: {err}", path.display()),
    })?;
    Ok(Some(value))
}

fn write_json(path: &Path, value: &Value) -> Result<(), AdapterError> {
    let pretty =
        serde_json::to_string_pretty(value).map_err(|err| AdapterError::InvalidAdapter {
            reason: err.to_string(),
        })?;
    fs::write(path, format!("{pretty}\n"))?;
    Ok(())
}

fn projects_header(key: &str) -> String {
    format!("[projects.\"{}\"]", escape_toml_key(key))
}

fn escape_toml_key(key: &str) -> String {
    let mut out = String::new();
    for ch in key.chars() {
        match ch {
            '\\' | '"' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push(other),
        }
    }
    out
}

fn section_range(text: &str, header: &str) -> Option<(usize, usize)> {
    let mut search = 0;
    while search < text.len() {
        let rest = &text[search..];
        let rel = rest.find(header)?;
        let start = search + rel;
        if start > 0 && !text[..start].ends_with('\n') && start != 0 {
            search = start + header.len();
            continue;
        }
        let after = start + header.len();
        let end = text[after..]
            .find("\n[")
            .map(|idx| after + idx + 1)
            .unwrap_or(text.len());
        return Some((start, end));
    }
    None
}

fn codex_section_has_trust(text: &str, key: &str) -> bool {
    let header = projects_header(key);
    let Some((start, end)) = section_range(text, &header) else {
        return false;
    };
    text[start..end]
        .lines()
        .any(|line| line.trim().starts_with("trust_level"))
}

fn strip_codex_trust(text: &str, key: &str) -> String {
    let header = projects_header(key);
    let Some((start, end)) = section_range(text, &header) else {
        return text.to_string();
    };
    let section = &text[start..end];
    let kept: Vec<&str> = section
        .lines()
        .filter(|line| !line.trim().starts_with("trust_level"))
        .collect();
    let only_header = kept.iter().all(|line| {
        let t = line.trim();
        t.is_empty() || t.starts_with('[')
    });
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    if !only_header {
        out.push_str(&kept.join("\n"));
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push_str(&text[end..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_forget_removes_only_trust_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude.json");
        fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "keep": true,
                "projects": {
                    "/tmp/example/wt": {
                        "hasTrustDialogAccepted": true,
                        "allowedTools": ["Read"]
                    },
                    "/tmp/example/keep": { "hasTrustDialogAccepted": true }
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let entry = TrustEntry {
            config_file: path.clone(),
            key: "/tmp/example/wt".into(),
        };
        assert!(claude_trust_exists(&entry).unwrap());
        claude_forget_trust(&entry).unwrap();
        assert!(!claude_trust_exists(&entry).unwrap());
        let root: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["keep"], true);
        assert_eq!(
            root["projects"]["/tmp/example/wt"]["allowedTools"][0],
            "Read"
        );
        assert!(
            root["projects"]["/tmp/example/wt"]
                .get("hasTrustDialogAccepted")
                .is_none()
        );
        assert_eq!(
            root["projects"]["/tmp/example/keep"]["hasTrustDialogAccepted"],
            true
        );
    }

    #[test]
    fn agy_forget_keeps_other_workspaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(
            &path,
            serde_json::to_string_pretty(&json!({
                "model": "keep-me",
                "trustedWorkspaces": ["/tmp/example/wt", "/tmp/example/keep"]
            }))
            .unwrap(),
        )
        .unwrap();
        let entry = TrustEntry {
            config_file: path.clone(),
            key: "/tmp/example/wt".into(),
        };
        assert!(agy_trust_exists(&entry).unwrap());
        agy_forget_trust(&entry).unwrap();
        let root: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(root["model"], "keep-me");
        assert_eq!(root["trustedWorkspaces"], json!(["/tmp/example/keep"]));
    }

    #[test]
    fn codex_forget_strips_trust_and_empty_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "keep = true\n\n[projects.\"/tmp/example/wt\"]\ntrust_level = \"trusted\"\n\n[projects.\"/tmp/example/keep\"]\ntrust_level = \"trusted\"\nother = 1\n",
        )
        .unwrap();
        let gone = TrustEntry {
            config_file: path.clone(),
            key: "/tmp/example/wt".into(),
        };
        let stay = TrustEntry {
            config_file: path.clone(),
            key: "/tmp/example/keep".into(),
        };
        assert!(codex_trust_exists(&gone).unwrap());
        assert!(codex_trust_exists(&stay).unwrap());
        codex_forget_trust(&gone).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("keep = true"));
        assert!(!text.contains("/tmp/example/wt"));
        assert!(codex_trust_exists(&stay).unwrap());
        assert!(text.contains("other = 1"));
    }

    #[test]
    fn git_common_dir_of_linked_worktree_is_the_main_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        std::process::Command::new("git")
            .args(["init", "--quiet", "-b", "main"])
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        std::process::Command::new("git")
            .args([
                "-c",
                "user.email=octryx@example.com",
                "-c",
                "user.name=octryx",
                "commit",
                "--allow-empty",
                "--quiet",
                "-m",
                "init",
            ])
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        let wt = tmp.path().join("wt");
        std::process::Command::new("git")
            .args([
                "worktree",
                "add",
                "--quiet",
                wt.to_str().unwrap(),
                "-b",
                "octryx-wt",
            ])
            .current_dir(&repo)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .unwrap();
        let common = git_common_dir(&wt).expect("git-common-dir");
        assert_eq!(
            fs::canonicalize(&common).unwrap(),
            fs::canonicalize(repo.join(".git")).unwrap()
        );
        let keys = git_writable_root_keys(&wt);
        assert!(keys.iter().any(|key| {
            fs::canonicalize(key)
                .ok()
                .is_some_and(|path| path == fs::canonicalize(repo.join(".git")).unwrap())
        }));
        assert!(keys.iter().any(|key| {
            fs::canonicalize(key).ok().is_some_and(|path| {
                path == fs::canonicalize(repo.join(".git/worktrees").join(wt.file_name().unwrap()))
                    .unwrap()
            })
        }));
    }
}

//! As concessões do cliente e da tarefa são independentes. O sandbox da
//! função sempre substitui as raízes amplas de projeto, inclusive no data dir.
use octryx_adapters::{SandboxKind, SandboxSpec, is_protected_worktree_path};
use octryx_core::config::FunctionConfig;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(crate) fn private_component(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".git"
            | ".octryx"
            | ".aws"
            | ".ssh"
            | ".env"
            | ".netrc"
            | ".npmrc"
            | ".codex"
            | ".claude"
            | ".agents"
            | ".gemini"
            | ".kiro"
            | ".kube"
            | ".secrets"
            | "auth.json"
            | "credentials.json"
            | "id_rsa"
            | "id_ed25519"
            | "octryx.toml"
    ) || name.starts_with(".env.")
        || [".pem", ".key", ".pfx", ".p12", ".keychain-db"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn relative(text: &str) -> Result<&Path, String> {
    if text.starts_with('~')
        || text.contains(['\\', ':', '*', '?', '[', ']', '{', '}'])
        || text.chars().any(char::is_control)
        || text
            .split('/')
            .any(|p| matches!(p, "" | "." | "..") || private_component(p))
        || is_protected_worktree_path(text)
    {
        return Err("raiz inválida, privada ou padrão sem suporte no escopo da função".into());
    }
    Ok(Path::new(text))
}

fn checked(root: &Path, rel: &Path) -> Result<Option<PathBuf>, String> {
    let mut path = root.to_path_buf();
    for part in rel {
        path.push(part);
        match path.symlink_metadata() {
            Ok(m) if m.is_symlink() || (!m.is_dir() && (!m.is_file() || m.nlink() > 1)) => {
                return Err("link ou arquivo especial no escopo da função".into());
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        }
    }
    if path.canonicalize().map_err(|e| e.to_string())? != path {
        return Err("caminho não canônico no escopo da função".into());
    }
    Ok(Some(path))
}

fn deny_secrets(path: &Path, denied: &mut Vec<PathBuf>, budget: &mut usize) -> Result<(), String> {
    let mut pending = vec![path.to_owned()];
    while let Some(dir) = pending.pop() {
        if !dir.is_dir() {
            continue;
        }
        for item in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            *budget = budget
                .checked_sub(1)
                .ok_or("escopo da função excede 100000 entradas")?;
            let item = item.map_err(|e| e.to_string())?;
            let m = fs::symlink_metadata(item.path()).map_err(|e| e.to_string())?;
            if m.is_symlink() {
                continue;
            }
            if private_component(&item.file_name().to_string_lossy())
                || (!m.is_dir() && (!m.is_file() || m.nlink() > 1))
            {
                denied.push(item.path());
            } else if m.is_dir() {
                pending.push(item.path());
            }
        }
    }
    Ok(())
}

// Contratos usam globs. Uma raiz recursiva pode ser reduzida por outra
// raiz, mas uma expressão arbitrária não vira permissão sobre o diretório pai.
fn writes(root: &Path, f: &FunctionConfig, contract: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for pattern in contract {
        let recursive = pattern.strip_suffix("/**");
        let task = if pattern == "**" {
            Path::new("")
        } else {
            relative(recursive.unwrap_or(pattern))?
        };
        for field in &f.write {
            let allowed = relative(field)?;
            let both = if task.starts_with(allowed) {
                task
            } else if allowed.starts_with(task) && (recursive.is_some() || pattern == "**") {
                allowed
            } else {
                continue;
            };
            if let Some(path) = checked(root, both)? {
                if path.is_dir() && recursive.is_none() && pattern != "**" {
                    return Err(
                        "use uma raiz terminada em /** no contrato para diretórios graváveis"
                            .into(),
                    );
                }
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Err("nenhuma raiz existente na interseção de write e allowed_paths".into());
    }
    Ok(paths)
}

pub(crate) fn scope_function(
    spec: &mut SandboxSpec,
    f: &FunctionConfig,
    contract: Option<&[String]>,
) -> Result<(), String> {
    if !spec.strict {
        return Err("função exige sandbox strict".into());
    }
    let root = spec.workdir.canonicalize().map_err(|e| e.to_string())?;
    let mut read = Vec::new();
    if f.permits("project.read") || f.permits("snapshot.read") {
        for path in &f.read {
            if let Some(p) = checked(&root, relative(path)?)? {
                read.push(p)
            }
        }
    }
    // Só o daemon manipula o Git em fluxos com funções. Nem worktree gerenciado
    // nem grants de sandbox do cliente podem reabrir a árvore por inteiro.
    spec.git = None;
    spec.lead_git = None;
    spec.extra_writable = if spec.kind == SandboxKind::Worker && f.permits("contract.write") {
        writes(
            &root,
            f,
            contract.ok_or("escrita de função requer contrato de tarefa")?,
        )?
    } else {
        vec![]
    };
    spec.workdir = root.clone();
    for path in &spec.strict_read {
        let external = path
            .canonicalize()
            .map_err(|e| format!("leitura strict indisponível: {e}"))?;
        if external.starts_with(&root) || root.starts_with(&external) {
            return Err("leitura strict não pode sobrepor o projeto da função".into());
        }
    }
    let mut budget = 100_000;
    for path in read.iter().chain(&spec.extra_writable) {
        deny_secrets(path, &mut spec.deny_read, &mut budget)?;
    }
    if spec.kind == SandboxKind::Worker && contract.is_some() {
        for name in [".octryx/task.json", ".octryx/feedback.md"] {
            if let Some(path) = checked(&root, Path::new(name))? {
                read.push(path);
            }
        }
    }
    spec.project_scope = Some(read);
    Ok(())
}

pub(crate) fn scope_checks(spec: &mut SandboxSpec) -> Result<(), String> {
    if !spec.strict {
        return Err("checks do fluxo exigem strict".into());
    }
    let root = spec.workdir.canonicalize().map_err(|e| e.to_string())?;
    spec.extra_writable.clear();
    spec.lead_git = None;
    spec.git = None;
    spec.deny_network = true;
    spec.proxy_port = None;
    spec.project_scope = Some(vec![root.clone()]);
    deny_secrets(&root, &mut spec.deny_read, &mut 100_000)
}

//! Guarda de leitura de `~/.claude` nas sessões do Claude Code (D39).
//!
//! No Claude Code, deny vence allow e é avaliado antes dos hooks, então uma regra
//! `Read(~/.claude/**)` não admite exceção. As regras estáticas cobrem os itens conhecidos e este
//! guarda, num hook `PreToolUse` com `onFailure: "block"`, nega todo o resto de `~/.claude`,
//! menos a memória do projeto e os `tool-results` da própria sessão. Roda no processo do hook,
//! sem daemon: a proteção não depende de ele estar de pé.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use regex::Regex;
use serde_json::Value;

use crate::trust::git_common_dir;

/// Nome do evento em `octryx hook claude-code <evento> [slug do projeto]`.
pub const CLAUDE_READ_GUARD_EVENT: &str = "ReadGuard";

/// Tools que leem arquivos ou rodam shell.
pub(crate) const READ_GUARD_MATCHER: &str = "Read|Grep|Glob|LSP|NotebookRead|Bash|Monitor";

/// O Claude encurta nomes de projeto maiores que isto com um hash: não dá para prever.
const MAX_PROJECT_SLUG: usize = 200;

const REASON: &str = "bloqueado pelo Octryx: em ~/.claude esta sessão só lê, com Read, Grep ou Glob, \
a memória do próprio projeto e os tool-results da própria sessão";

/// Decide um payload `PreToolUse`. `Err` traz o motivo da negação, inclusive em caso de dúvida.
///
/// `memory_project` é a pasta do projeto em `~/.claude/projects`, fixada quando a sessão sobe;
/// a pasta dos `tool-results` vem do `transcript_path` que o próprio Claude informa.
pub fn claude_read_guard(
    payload: &Value,
    home: &Path,
    memory_project: Option<&str>,
) -> Result<(), String> {
    let tool = payload.get("tool_name").and_then(Value::as_str);
    let input = payload.get("tool_input").and_then(Value::as_object);
    let (Some(tool), Some(input)) = (tool, input) else {
        return Err(format!("{REASON} (payload do hook sem tool)"));
    };
    if !home.is_absolute() {
        return Err(format!("{REASON} (HOME inválido)"));
    }
    let text = |key: &str| input.get(key).and_then(Value::as_str);

    if matches!(tool, "Bash" | "Monitor") {
        return check_shell(text("command").unwrap_or_default(), home);
    }

    let guard = Guard::new(payload, home, memory_project);
    let cwd = payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let absolute = |raw: &str| -> Result<PathBuf, String> {
        let path = expand_home(raw, home);
        if path.is_absolute() {
            return Ok(path);
        }
        cwd.as_ref()
            .filter(|cwd| cwd.is_absolute())
            .map(|cwd| cwd.join(path))
            .ok_or_else(|| format!("{REASON} (caminho relativo sem cwd)"))
    };

    match tool {
        "Grep" => guard.check_search(&absolute(text("path").unwrap_or("."))?),
        "Glob" => {
            let root = absolute(text("path").unwrap_or("."))?;
            let (prefix, rest) = split_glob(text("pattern").unwrap_or_default());
            if rest.contains("..") {
                return Err(format!("{REASON} (padrão com '..')"));
            }
            let prefix = expand_home(&prefix, home);
            if prefix.is_absolute() && text("path").is_some() {
                guard.check_search(&root)?;
            }
            guard.check_search(&root.join(prefix))
        }
        _ => {
            let mut found = false;
            for key in ["file_path", "filePath", "notebook_path", "path"] {
                if let Some(raw) = text(key) {
                    found = true;
                    guard.check_file(&absolute(raw)?)?;
                }
            }
            if found {
                Ok(())
            } else {
                Err(format!("{REASON} (tool {tool} sem caminho)"))
            }
        }
    }
}

/// Nome da pasta do projeto em `~/.claude/projects` cuja memória a sessão usa. O Claude junta os
/// worktrees de um repositório na memória do checkout principal; sem git, vale a própria pasta.
pub(crate) fn memory_project_slug(workdir: &Path) -> Option<String> {
    let workdir = fs::canonicalize(workdir).ok()?;
    let root = workdir
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map_or_else(
            || workdir.clone(),
            |top| match git_common_dir(top) {
                Some(common) if common.file_name().is_some_and(|name| name == ".git") => common
                    .parent()
                    .and_then(|main| fs::canonicalize(main).ok())
                    .unwrap_or_else(|| top.to_path_buf()),
                _ => top.to_path_buf(),
            },
        );
    let slug: String = root
        .to_str()?
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    is_project_slug(&slug).then_some(slug)
}

fn is_project_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= MAX_PROJECT_SLUG
        && slug
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

struct Guard {
    /// `~/.claude` como escrito e resolvido.
    logical_root: PathBuf,
    real_root: PathBuf,
    /// Pastas liberadas, relativas a `~/.claude`.
    allowed: Vec<PathBuf>,
}

impl Guard {
    fn new(payload: &Value, home: &Path, memory_project: Option<&str>) -> Self {
        let logical_root = home.join(".claude");
        let real_root = fs::canonicalize(&logical_root).unwrap_or_else(|_| logical_root.clone());
        let mut allowed = Vec::new();
        if let Some(slug) = memory_project.filter(|slug| is_project_slug(slug)) {
            allowed.push(Path::new("projects").join(slug).join("memory"));
        }
        if let Some(session) = own_session_dir(payload, &logical_root) {
            allowed.push(session.join("tool-results"));
        }
        Self {
            logical_root,
            real_root,
            allowed,
        }
    }

    /// Um caminho só passa se estiver fora de `~/.claude`, ou dentro de uma pasta liberada, tanto
    /// como foi escrito quanto depois de resolver links. Resolver os dois lados impede que um link
    /// leve de uma pasta liberada para outra, ou de fora para dentro.
    fn check_file(&self, path: &Path) -> Result<(), String> {
        let logical = normalize(path);
        let real = resolve(path)?;
        let logical_inside = starts_with_ignore_case(&logical, &self.logical_root)
            || starts_with_ignore_case(&logical, &self.real_root);
        let real_inside = self.is_inside(&real);
        if !logical_inside && !real_inside {
            return Ok(());
        }
        let real_allowed = self.allowed.iter().any(|dir| {
            let dir = self.real_root.join(dir);
            // A própria pasta liberada não pode ser um link para outro lugar.
            fs::canonicalize(&dir).is_ok_and(|canonical| canonical == dir) && real.starts_with(&dir)
        });
        let logical_allowed = !logical_inside
            || self.allowed.iter().any(|dir| {
                logical.starts_with(self.logical_root.join(dir))
                    || logical.starts_with(self.real_root.join(dir))
            });
        if real_allowed && logical_allowed {
            Ok(())
        } else {
            Err(REASON.to_string())
        }
    }

    /// Busca recursiva: além das regras de arquivo, não pode partir de uma pasta que contenha
    /// `~/.claude`.
    fn check_search(&self, root: &Path) -> Result<(), String> {
        self.check_file(root)?;
        let real = resolve(root)?;
        let contains = [&self.logical_root, &self.real_root].iter().any(|claude| {
            starts_with_ignore_case(claude, &real)
                || starts_with_ignore_case(claude, &normalize(root))
                || claude.ancestors().any(|dir| same_file(dir, &real))
        });
        if contains {
            return Err(format!(
                "{REASON} (a busca partiria de uma pasta que contém ~/.claude; escolha uma subpasta)"
            ));
        }
        Ok(())
    }

    /// Compara por nome, sem diferenciar maiúsculas, e por inode: cobre outro caminho para a
    /// mesma pasta (`/System/Volumes/Data/...`, bind mount).
    fn is_inside(&self, real: &Path) -> bool {
        starts_with_ignore_case(real, &self.real_root)
            || starts_with_ignore_case(real, &self.logical_root)
            || real.ancestors().any(|dir| same_file(dir, &self.real_root))
    }
}

/// `projects/<projeto>/<id>` da sessão atual, a partir de `transcript_path`
/// (`~/.claude/projects/<projeto>/<id>.jsonl`). `None` se algo não bater.
fn own_session_dir(payload: &Value, claude_dir: &Path) -> Option<PathBuf> {
    let session = payload.get("session_id")?.as_str()?;
    uuid::Uuid::parse_str(session).ok()?;
    let transcript = Path::new(payload.get("transcript_path")?.as_str()?);
    let relative = transcript.strip_prefix(claude_dir.join("projects")).ok()?;
    let mut parts = relative.components();
    let (Component::Normal(project), Component::Normal(file), None) =
        (parts.next()?, parts.next()?, parts.next())
    else {
        return None;
    };
    (file.to_str()? == format!("{session}.jsonl"))
        .then(|| Path::new("projects").join(project).join(session))
}

fn expand_home(raw: &str, home: &Path) -> PathBuf {
    match raw.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(raw),
    }
}

/// Remove `.` e `..` sem tocar no disco.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Caminho com links e `..` resolvidos pelo sistema. O trecho final pode não existir; link
/// quebrado, laço, pasta ilegível ou `..` depois de algo inexistente contam como dúvida.
fn resolve(path: &Path) -> Result<PathBuf, String> {
    let mut missing: Vec<OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        match fs::canonicalize(&current) {
            Ok(mut real) => {
                real.extend(missing.iter().rev());
                return Ok(real);
            }
            Err(err)
                if err.kind() == std::io::ErrorKind::NotFound
                    && fs::symlink_metadata(&current).is_err() =>
            {
                let (Some(name), Some(parent)) = (current.file_name(), current.parent()) else {
                    return Err(format!("{REASON} (caminho não resolvido)"));
                };
                missing.push(name.to_os_string());
                current = parent.to_path_buf();
            }
            Err(_) => return Err(format!("{REASON} (caminho não resolvido)")),
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

fn starts_with_ignore_case(path: &Path, base: &Path) -> bool {
    let mut path = path.components();
    base.components().all(|expected| {
        path.next().is_some_and(|part| {
            part.as_os_str().to_string_lossy().to_lowercase()
                == expected.as_os_str().to_string_lossy().to_lowercase()
        })
    })
}

/// Separa a pasta literal de um glob: até o último `/` antes do primeiro metacaractere. O nome
/// final fica no resto mesmo sem metacaractere, porque sem `/` ele casa em qualquer profundidade.
fn split_glob(pattern: &str) -> (String, &str) {
    let meta = pattern
        .find(['*', '?', '[', '{', '!', '(', '\\'])
        .unwrap_or(pattern.len());
    let cut = pattern[..meta].rfind('/').map_or(0, |slash| slash + 1);
    (pattern[..cut].to_string(), &pattern[cut..])
}

/// Bash não tem caminho resolvível com segurança, então qualquer menção a `~/.claude` ou a
/// `.claude/projects` é negada; as pastas liberadas são lidas com Read, Grep ou Glob. É uma rede
/// sobre o texto, como `[policy]`: não vê um caminho montado em tempo de execução.
fn check_shell(command: &str, home: &Path) -> Result<(), String> {
    // Aspas e barras invertidas não mudam o caminho que o shell usa.
    let plain: String = command
        .chars()
        .filter(|ch| !matches!(ch, '"' | '\'' | '\\'))
        .collect();
    let mut homes = vec![
        r"~[A-Za-z0-9._-]*".to_string(),
        r"\$HOME".to_string(),
        r"\$\{HOME[^}]*\}".to_string(),
        regex::escape(&home.to_string_lossy()),
    ];
    if let Ok(real) = fs::canonicalize(home) {
        homes.push(regex::escape(&real.to_string_lossy()));
    }
    let pattern = format!(
        r"(?i)(?:(?:{})/+(?:\./+)*\.claude(?:[^A-Za-z0-9._-]|$)|\.claude/+(?:\./+)*projects(?:[^A-Za-z0-9._-]|$))",
        homes.join("|")
    );
    let mention = Regex::new(&pattern).map_err(|err| format!("{REASON} ({err})"))?;
    if mention.is_match(&plain) {
        return Err(REASON.to_string());
    }
    Ok(())
}

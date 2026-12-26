//! Workspace local. Descoberta apenas na raiz ou em filhos imediatos.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub const FILE: &str = "octryx.workspace.toml";
type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Project {
    #[serde(default, skip_serializing_if = "crate::access::Access::empty")]
    pub access: crate::access::Access,
    pub id: String,
    pub path: PathBuf,
    pub base: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub pr: Option<u64>,
    #[serde(default)]
    pub head: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(default, skip_serializing_if = "crate::access::Access::empty")]
    pub access: crate::access::Access,
    pub projects: Vec<Project>,
    pub release: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Workspace {
    pub root: PathBuf,
    pub selected: Option<String>,
    pub manifest: Manifest,
}

fn git(path: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(path)
        .env_clear()
        .env("PATH", std::env::var_os("PATH")?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .ok()?;
    out.status.success().then_some(())?;
    Some(String::from_utf8(out.stdout).ok()?.trim_end().to_string())
}

fn repository(path: &Path) -> bool {
    path.join(".git")
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir() || m.is_file())
        && git(path, &["rev-parse", "--show-toplevel"]).and_then(|s| fs::canonicalize(s).ok())
            == path.canonicalize().ok()
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && !id.starts_with(['.', '-'])
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn valid_branch(name: &str) -> bool {
    name.len() <= 180
        && !name.contains("..")
        && name
            .split('/')
            .all(|s| valid_id(s) && !s.ends_with('.') && !s.ends_with(".lock"))
}

impl Manifest {
    pub fn encode(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn order(&self) -> Result<Vec<String>> {
        let mut order = Vec::new();
        while order.len() < self.projects.len() {
            let next = self
                .projects
                .iter()
                .find(|p| !order.contains(&p.id) && p.depends_on.iter().all(|d| order.contains(d)))
                .ok_or("dependência desconhecida ou ciclo no workspace")?;
            order.push(next.id.clone());
        }
        Ok(order)
    }

    fn validate(&self, root: &Path) -> Result<()> {
        if self.projects.is_empty()
            || self.projects.len() > 64
            || self
                .release
                .as_deref()
                .is_some_and(|t| !valid_id(t) || !valid_branch(t))
        {
            return Err("workspace inválido (1 a 64 projetos e tag simples)".into());
        }
        let mut ids = BTreeSet::new();
        let mut paths = BTreeSet::new();
        for p in &self.projects {
            let name = p.path.to_str().ok_or("caminho inválido")?;
            if !valid_id(&p.id)
                || !ids.insert(p.id.to_lowercase())
                || !valid_branch(&p.base)
                || !(valid_id(name) || name == "." && self.projects.len() == 1)
                || p.pr == Some(0)
                || [&p.head, &p.target]
                    .into_iter()
                    .flatten()
                    .any(|s| s.len() != 40 || !s.bytes().all(|c| c.is_ascii_hexdigit()))
            {
                return Err(format!(
                    "id repetido ou projeto inválido: {}",
                    p.id.escape_default()
                ));
            }
            let path = root.join(name);
            if !path.symlink_metadata().is_ok_and(|m| m.is_dir())
                || !repository(&path)
                || (path.join(".git").is_file()
                    && !git(
                        &path,
                        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                    )
                    .is_some_and(|s| Path::new(&s).file_name().is_some_and(|n| n == ".git")))
                || !paths.insert(path.canonicalize().map_err(|e| e.to_string())?)
            {
                return Err(format!("caminho Git inválido ou duplicado: {name}"));
            }
        }
        self.order().map(|_| ())
    }
}

impl Workspace {
    pub fn configured(dir: &Path) -> Result<Option<Self>> {
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        // O diretório da sessão pode ser uma subpasta ou uma worktree fora
        // do workspace. Procure o manifesto também na raiz principal do Git.
        let mut roots = vec![dir.clone()];
        if let Some(top) = dir.ancestors().find(|p| p.join(".git").exists()) {
            roots.push(top.to_owned());
            if top.join(".git").is_file() {
                let common = git(
                    top,
                    &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                )
                .ok_or("não foi possível resolver a worktree")?;
                let common = fs::canonicalize(common).map_err(|e| e.to_string())?;
                if common.file_name().is_some_and(|n| n == ".git")
                    && let Some(main) = common.parent()
                {
                    roots.push(main.to_owned());
                }
            }
        }
        let candidates = roots
            .iter()
            .flat_map(|r| [Some(r.as_path()), r.parent()])
            .flatten()
            .collect::<BTreeSet<_>>();
        let mut found = None;
        for candidate in candidates {
            match candidate.join(FILE).symlink_metadata() {
                Ok(_) if found.is_some() => {
                    return Err("manifestos de workspace sobrepostos".into());
                }
                Ok(_) => found = Some(candidate),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        let Some(root) = found else { return Ok(None) };
        let file = root.join(FILE);
        if !file
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 65536)
        {
            return Err("manifesto de workspace inválido".into());
        }
        let manifest: Manifest =
            toml::from_str(&fs::read_to_string(file).map_err(|e| e.to_string())?)
                .map_err(|_| "formato inválido em octryx.workspace.toml")?;
        manifest.validate(root)?;
        let mut selected = None;
        for p in &manifest.projects {
            let path = root
                .join(&p.path)
                .canonicalize()
                .map_err(|e| e.to_string())?;
            if roots.contains(&path) && selected.replace(p.id.clone()).is_some() {
                return Err("worktree com mais de um projeto possível".into());
            }
        }
        Ok(Some(Self {
            root: root.to_owned(),
            manifest,
            selected,
        }))
    }

    pub fn discover(dir: &Path) -> Result<Self> {
        let root = dir.canonicalize().map_err(|e| e.to_string())?;
        let mut paths = Vec::new();
        if repository(&root) {
            paths.push(PathBuf::from("."));
        } else {
            for (i, entry) in fs::read_dir(&root).map_err(|e| e.to_string())?.enumerate() {
                if i >= 512 {
                    return Err("mais de 512 entradas, defina octryx.workspace.toml".into());
                }
                let entry = entry.map_err(|e| e.to_string())?;
                if entry.file_type().is_ok_and(|t| t.is_dir())
                    && !entry.file_name().as_encoded_bytes().starts_with(b".")
                    && repository(&entry.path())
                {
                    paths.push(PathBuf::from(entry.file_name()));
                }
            }
        }
        paths.sort();
        let mut selected = None;
        let mut projects = Vec::new();
        for path in paths {
            let id = if path == Path::new(".") {
                let id = root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| valid_id(s))
                    .unwrap_or("root")
                    .to_owned();
                selected = Some(id.clone());
                id
            } else {
                path.to_str().ok_or("caminho inválido")?.to_owned()
            };
            let base = git(&root.join(&path), &["symbolic-ref", "--short", "HEAD"])
                .unwrap_or_else(|| "HEAD".into());
            projects.push(Project {
                access: Default::default(),
                id,
                path,
                base,
                depends_on: vec![],
                pr: None,
                head: None,
                target: None,
            });
        }
        let manifest = Manifest {
            access: Default::default(),
            projects,
            release: None,
        };
        if !manifest.projects.is_empty() {
            manifest.validate(&root)?;
        }
        Ok(Self {
            root,
            manifest,
            selected,
        })
    }

    pub fn project(&self, id: &str) -> Result<&Project> {
        self.manifest
            .projects
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| "projeto desconhecido".into())
    }
    pub fn current(&self) -> Result<&Project> {
        self.project(
            self.selected
                .as_deref()
                .ok_or("selecione um projeto com octryx workspace run <id> <perfil>")?,
        )
    }

    pub fn ready(&self, p: &Project, tagged: bool) -> bool {
        let (Some(head), Some(target), Some(_)) = (&p.head, &p.target, p.pr) else {
            return false;
        };
        let dir = self.root.join(&p.path);
        let resolve = |name: &str| {
            git(
                &dir,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{name}^{{commit}}"),
                ],
            )
        };
        let base = if p.base == "HEAD" {
            "HEAD".to_string()
        } else {
            format!("refs/heads/{}", p.base)
        };
        resolve(&base).as_ref() == Some(target)
            && git(&dir, &["merge-base", "--is-ancestor", head, target]).is_some()
            && (!tagged
                || self.manifest.release.as_ref().is_some_and(|tag| {
                    resolve(&format!("refs/tags/{tag}")).as_ref() == Some(target)
                }))
    }
}

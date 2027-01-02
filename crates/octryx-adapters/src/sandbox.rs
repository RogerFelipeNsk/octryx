//! Geração de perfis Seatbelt para workers, revisores e checks (EXEC-013, R1/R2).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const HOME_BEHAVIOR_PATHS: &[&str] = &[
    ".config/octryx/config.toml",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/CLAUDE.md",
    ".claude/hooks",
    ".claude/commands",
    ".claude/agents",
    ".kiro/settings",
    ".kiro/agents",
    ".kiro/hooks",
    ".kiro/steering",
    ".kiro/powers",
    ".codex/hooks.json",
    ".codex/AGENTS.md",
    ".gemini/settings.json",
    ".gemini/GEMINI.md",
    ".zshrc",
    ".zprofile",
    ".bashrc",
    ".bash_profile",
    ".profile",
    ".local/bin",
];

/// Configuração de agente e do Octryx no worktree que worker, revisor e checks não gravam (F2, D53):
/// mudam o comportamento da próxima sessão. Relativos à raiz do worktree; cada item vale para o
/// caminho e tudo abaixo dele. Nenhum adapter precisa gravar aqui durante a sessão: o daemon
/// materializa os arquivos antes, fora do sandbox.
pub const PROTECTED_WORKTREE_PATHS: &[&str] = &[
    "octryx",
    "octryx.toml",
    "octryx-playbook.md",
    ".mcp.json",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/hooks",
    ".claude/agents",
    ".claude/commands",
    ".codex",
    ".kiro/settings",
    ".kiro/hooks",
    ".kiro/agents",
    ".gemini/settings.json",
    ".agents/hooks.json",
];

/// Componentes normalizados (sem `.`, `..` resolvido, minúsculos) de um caminho relativo ao worktree.
/// `None` quando o caminho sai do worktree ou está vazio. A comparação ignora maiúsculas porque o
/// APFS padrão não as distingue.
fn worktree_components(rel: &str) -> Option<Vec<String>> {
    let mut parts: Vec<String> = Vec::new();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other.to_ascii_lowercase()),
        }
    }
    (!parts.is_empty()).then_some(parts)
}

/// `true` se o caminho (relativo ao worktree) é protegido, está dentro de um protegido ou é um
/// diretório-pai que contém um (trocar `.claude` por um link atinge o que há dentro dele).
#[must_use]
pub fn is_protected_worktree_path(rel: &str) -> bool {
    let Some(path) = worktree_components(rel) else {
        return false;
    };
    PROTECTED_WORKTREE_PATHS.iter().any(|entry| {
        let entry = worktree_components(entry).unwrap_or_default();
        path.starts_with(&entry) || entry.starts_with(&path)
    })
}

/// Diretórios-pai (relativos) que contêm algum caminho protegido, sem repetição.
fn protected_parent_dirs() -> Vec<&'static str> {
    let mut dirs: Vec<&'static str> = PROTECTED_WORKTREE_PATHS
        .iter()
        .filter_map(|entry| entry.rsplit_once('/').map(|(parent, _)| parent))
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

/// Caminhos autorizados pelo ruleset Landlock serializado.
/// `read` pode conter arquivos e diretórios; o lançador aplica `from_read` e, para arquivos,
/// mascara os direitos com `from_file`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LandlockRules {
    pub version: u32,
    pub read: Vec<PathBuf>,
    pub write_dirs: Vec<PathBuf>,
    pub write_files: Vec<PathBuf>,
    /// Quando `true`, o lançador bloqueia `bind`/`connect` TCP via Landlock ABI 4+.
    #[serde(default)]
    pub deny_network: bool,
    /// Exceção para conexão TCP. O Landlock filtra a porta, não o endereço.
    #[serde(default)]
    pub proxy_port: Option<u16>,
}

const SHARED_CACHES: &[&str] = &[
    ".cache",
    "Library/Caches",
    ".npm",
    ".cargo/registry",
    ".cargo/git",
];

const LEAD_BUILD_CACHES: &[&str] = &[
    ".gradle/caches",
    ".gradle/wrapper",
    ".gradle/daemon",
    ".gradle/native",
    ".m2/repository",
    "go/pkg/mod",
    ".bun/install/cache",
    ".yarn/berry/cache",
    "Library/pnpm/store",
    ".local/share/pnpm/store",
];

/// Processo que receberá o perfil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxKind {
    Lead,
    Worker,
    Reviewer,
    Checks,
}

/// Diretórios Git liberados para escrita pelo lead (exceto `hooks/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadGitDirs {
    /// Raiz do repositório ou worktree Git do lead.
    pub repo_root: PathBuf,
    /// Diretório Git comum (`--git-common-dir`).
    pub common_dir: PathBuf,
    /// Diretório Git privado do worktree ligado (`--git-dir`), quando difere de `common_dir`.
    pub private_dir: Option<PathBuf>,
}

/// Forma de conceder acesso de escrita a um caminho de estado do adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxPath {
    /// Diretório e descendentes.
    Subpath(PathBuf),
    /// Um único caminho literal.
    Literal(PathBuf),
    /// Expressão regular SBPL completa, incluindo âncoras quando necessárias.
    Regex(String),
}

/// Caminhos do repositório Git que o worker pode atualizar na própria branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitWriteSet {
    /// Diretório Git comum (`.git` do repositório principal).
    pub common_dir: PathBuf,
    /// Diretório privado desta worktree em `common_dir/worktrees`.
    pub worktree_name: String,
    /// Branch atual, sem `refs/heads/`.
    pub branch: String,
    /// `true` somente quando o repositório não é uma linked worktree gerenciada.
    pub unmanaged: bool,
    /// Diretório `refs/heads` quando precisa ser criado para esta branch.
    pub refs_parent_to_create: Option<PathBuf>,
}

/// Entradas para gerar um perfil SBPL. A função não consulta o ambiente nem escreve arquivos.
#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub kind: SandboxKind,
    pub workdir: PathBuf,
    pub git: Option<GitWriteSet>,
    /// Diretórios Git do lead (usado apenas em `SandboxKind::Lead`).
    pub lead_git: Option<LeadGitDirs>,
    pub home: PathBuf,
    pub tmp_dirs: Vec<PathBuf>,
    pub state_dirs: Vec<SandboxPath>,
    pub extra_writable: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    /// Quando `true` em `SandboxKind::Checks`, bloqueia rede no perfil/regras gerados.
    /// Nunca é aplicado a `Worker` nem a `Reviewer`.
    pub deny_network: bool,
    pub data_dir: PathBuf,
    pub strict: bool,
    pub proxy_port: Option<u16>,
    pub cache_dir: Option<PathBuf>,
    /// Raízes explícitas de leitura. Quando presentes, substituem o workdir
    /// implícito e a escrita fica limitada a extra_writable e cache privado.
    pub project_scope: Option<Vec<PathBuf>>,
    pub strict_read: Vec<PathBuf>,
}

impl SandboxSpec {
    fn network(&self) -> std::io::Result<(bool, Option<u16>)> {
        if self.project_scope.is_some()
            && (!self.strict
                || self.git.is_some()
                || self.lead_git.is_some()
                || (self.kind != SandboxKind::Worker && !self.extra_writable.is_empty()))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "escopo de função exige strict sem acesso direto ao Git nem escrita global",
            ));
        }
        if self.proxy_port == Some(0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "porta de proxy inválida",
            ));
        }
        if self.kind == SandboxKind::Checks && self.deny_network {
            return Ok((true, None));
        }
        Ok((self.strict || self.proxy_port.is_some(), self.proxy_port))
    }

    fn read_roots(&self, system: &[&str]) -> std::io::Result<Vec<PathBuf>> {
        let mut roots = self
            .project_scope
            .clone()
            .unwrap_or_else(|| vec![self.workdir.clone()]);
        roots.extend(self.strict_read.iter().cloned());
        roots.extend(self.extra_writable.iter().cloned());
        roots.extend(self.cache_dir.iter().cloned());
        if let Some(git) = &self.git {
            roots.push(absolute_path(&self.workdir, &git.common_dir));
        }
        if let Some(git) = &self.lead_git {
            roots.push(git.repo_root.clone());
            roots.push(absolute_path(&self.workdir, &git.common_dir));
            if let Some(private) = &git.private_dir {
                roots.push(absolute_path(&self.workdir, private));
            }
        }
        let home = canonical_or_nearest(&self.home)?;
        let data = canonical_or_nearest(&self.data_dir)?;
        for root in &mut roots {
            *root = canonical_or_nearest(root)?;
            if home.starts_with(&*root) || data.starts_with(&*root) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!(
                        "raiz de leitura ampla demais para strict: {}",
                        root.display()
                    ),
                ));
            }
        }
        roots.extend(system.iter().map(PathBuf::from));
        Ok(roots)
    }
}

/// Gera o perfil Seatbelt; caminhos ausentes são resolvidos pelo ancestral existente mais próximo.
pub fn generate_profile(spec: &SandboxSpec) -> Result<String, std::io::Error> {
    let mut out = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    let mut writable = Vec::new();
    if spec.strict {
        // O carregador do macOS exige acesso literal a /, sem liberar descendentes.
        out.push_str("(deny file-read*)\n(allow file-read* (literal \"/\"))\n(deny mach-lookup)\n");
        // A resolução de /var/folders (TMPDIR), /tmp e /etc exige metadados dos links.
        out.push_str(
            "(allow file-read-metadata (literal \"/var\") (literal \"/tmp\") (literal \"/etc\"))\n",
        );
        for path in spec.read_roots(&[
            "/bin",
            "/sbin",
            "/usr/bin",
            "/usr/sbin",
            "/usr/lib",
            "/usr/libexec",
            "/usr/share",
            "/System/Library",
            "/private/var/select/sh",
            "/private/etc/hosts",
            "/private/etc/resolv.conf",
            "/dev/null",
            "/dev/zero",
            "/dev/random",
            "/dev/urandom",
            "/dev/tty",
            "/dev/fd",
        ])? {
            out.push_str(&format!(
                "(allow file-read* (subpath \"{}\"))\n",
                sbpl_escape(&path.to_string_lossy())
            ));
        }
    }
    if spec.strict || spec.cache_dir.is_some() {
        writable.push((PathBuf::from("/dev/null"), true));
        writable.push((PathBuf::from("/dev/tty"), true));
    } else {
        writable.push((PathBuf::from("/dev"), false));
        writable.push((PathBuf::from("/private/tmp"), false));
        writable.push((PathBuf::from("/private/var/folders"), false));
        writable.extend(spec.tmp_dirs.iter().cloned().map(|path| (path, false)));
    }

    match spec.kind {
        _ if spec.project_scope.is_some() => {}
        SandboxKind::Worker | SandboxKind::Checks => {
            writable.push((spec.workdir.clone(), false));
        }
        SandboxKind::Lead => {
            if let Some(lead_git) = &spec.lead_git {
                writable.push((lead_git.repo_root.clone(), false));
                writable.push((absolute_path(&spec.workdir, &lead_git.common_dir), false));
                if let Some(private_dir) = &lead_git.private_dir {
                    writable.push((absolute_path(&spec.workdir, private_dir), false));
                }
            } else {
                writable.push((spec.workdir.clone(), false));
            }
        }
        SandboxKind::Reviewer => {}
    }
    if matches!(
        spec.kind,
        SandboxKind::Worker | SandboxKind::Reviewer | SandboxKind::Checks
    ) && let Some(git) = &spec.git
    {
        if git.unmanaged {
            tracing::warn!(path = %git.common_dir.display(), "worktree Git não gerenciada: liberando o diretório Git inteiro");
        }
        writable.extend(git_write_paths(spec, git)?);
    }
    if !spec.strict && spec.cache_dir.is_none() {
        for cache in SHARED_CACHES {
            writable.push((spec.home.join(cache), false));
        }
        if spec.kind == SandboxKind::Lead {
            for cache in LEAD_BUILD_CACHES {
                writable.push((spec.home.join(cache), false));
            }
        }
    }
    writable.extend(
        spec.extra_writable
            .iter()
            .cloned()
            .map(|path| (path, false)),
    );

    for (path, literal) in writable {
        push_allow(&mut out, &path, literal)?;
    }
    if !spec.strict && spec.kind != SandboxKind::Checks {
        for path in &spec.state_dirs {
            match path {
                SandboxPath::Subpath(path) => push_allow(&mut out, path, false)?,
                SandboxPath::Literal(path) => push_allow(&mut out, path, true)?,
                SandboxPath::Regex(pattern) => push_regex_allow(&mut out, pattern),
            }
        }
    }

    // Revoke mutable harness behavior even when it is under an adapter state directory.
    for path in HOME_BEHAVIOR_PATHS {
        push_deny(&mut out, &spec.home.join(path))?;
    }
    push_deny(&mut out, &spec.data_dir)?;
    if let Some(cache) = &spec.cache_dir {
        push_allow(&mut out, cache, false)?;
    }
    if matches!(spec.kind, SandboxKind::Worker | SandboxKind::Checks) {
        if spec.project_scope.is_none() {
            push_allow_within_data_dir(&mut out, &spec.data_dir, &spec.workdir, false)?;
        } else {
            for path in &spec.extra_writable {
                push_allow_within_data_dir(&mut out, &spec.data_dir, path, path.is_file())?;
            }
        }
        if let Some(git) = &spec.git {
            for (path, literal) in git_write_paths(spec, git)? {
                push_allow_within_data_dir(&mut out, &spec.data_dir, &path, literal)?;
            }
        }
    }
    // O gitdir comum pode cair sob uma raiz gravável genérica (repositório em `/tmp`, por
    // exemplo). Nega-o inteiro e reabre só o conjunto da própria branch: sem isso o worker
    // gravaria `refs/heads/main`, `config` ou `hooks/` de um repositório guardado ali.
    if let Some(git) = &spec.git
        && !git.unmanaged
        && matches!(spec.kind, SandboxKind::Worker)
    {
        let common_dir = if git.common_dir.is_absolute() {
            git.common_dir.clone()
        } else {
            spec.workdir.join(&git.common_dir)
        };
        push_deny(&mut out, &common_dir)?;
        for (path, literal) in git_write_paths(spec, git)? {
            push_allow(&mut out, &path, literal)?;
        }
    }
    // O lead grava no git dir comum e no privado do worktree, mas nunca em `hooks/`.
    if spec.kind == SandboxKind::Lead
        && let Some(lead_git) = &spec.lead_git
    {
        let common_dir = absolute_path(&spec.workdir, &lead_git.common_dir);
        push_deny(&mut out, &common_dir.join("hooks"))?;
        if let Some(private_dir) = &lead_git.private_dir {
            push_deny(
                &mut out,
                &absolute_path(&spec.workdir, private_dir).join("hooks"),
            )?;
        }
    }
    if spec.kind != SandboxKind::Lead {
        push_protected_worktree_denies(&mut out, &spec.workdir)?;
    }
    if spec.cache_dir.is_some() {
        for cache in SHARED_CACHES.iter().chain(LEAD_BUILD_CACHES) {
            push_deny(&mut out, &spec.home.join(cache))?;
        }
    }
    if spec.strict || spec.kind != SandboxKind::Lead {
        for path in &spec.deny_read {
            push_read_deny(&mut out, path)?;
        }
    }
    if spec.strict {
        // Cobre também HOME sintético e acessos por caminhos explicitamente liberados.
        out.push_str(
            r##"(deny file-read* file-write* (regex #"(^|/)Library/Keychains(/|$)"))
"##,
        );
    }
    let (deny_network, proxy_port) = spec.network()?;
    if deny_network {
        out.push_str("(deny network*)\n");
        if matches!(spec.kind, SandboxKind::Lead | SandboxKind::Worker) {
            // Hooks e MCP usam apenas o socket de controle. Não reabra o diretório de dados.
            let socket = canonical_or_nearest(&spec.data_dir)?.join("octryxd.sock");
            out.push_str(&format!(
                "(allow network-outbound (remote unix-socket (literal \"{}\")))\n",
                sbpl_escape(&socket.to_string_lossy())
            ));
        }
        if let Some(port) = proxy_port {
            out.push_str(&format!(
                "(allow network-outbound (remote tcp \"localhost:{port}\"))\n"
            ));
        }
    }
    Ok(out)
}

/// Gera permissões Landlock com a mesma entrada usada para o perfil Seatbelt.
pub fn generate_landlock_rules(spec: &SandboxSpec) -> Result<LandlockRules, std::io::Error> {
    let (deny_network, proxy_port) = spec.network()?;
    let mut read = if spec.strict {
        let mut granted = Vec::new();
        for path in spec.read_roots(&[
            "/bin",
            "/sbin",
            "/lib",
            "/lib64",
            "/usr/bin",
            "/usr/sbin",
            "/usr/lib",
            "/usr/lib64",
            "/usr/libexec",
            "/usr/share",
            "/etc/ld.so.cache",
            "/etc/hosts",
            "/etc/resolv.conf",
            "/etc/nsswitch.conf",
            "/etc/ssl/certs",
            "/dev/null",
            "/dev/zero",
            "/dev/urandom",
            "/dev/random",
        ])? {
            granted.extend(cover(&path, &spec.deny_read)?);
        }
        granted
    } else if spec.kind == SandboxKind::Lead {
        cover(Path::new("/"), &[])?
    } else {
        cover(Path::new("/"), &spec.deny_read)?
    };

    let mut roots = if spec.strict || spec.cache_dir.is_some() {
        vec![PathBuf::from("/dev/null")]
    } else {
        let mut roots: Vec<_> = ["/dev", "/tmp", "/var/tmp", "/dev/shm"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        roots.extend(spec.tmp_dirs.iter().cloned());
        roots
    };
    match spec.kind {
        _ if spec.project_scope.is_some() => {}
        SandboxKind::Worker | SandboxKind::Checks => roots.push(spec.workdir.clone()),
        SandboxKind::Lead => {
            if let Some(lead_git) = &spec.lead_git {
                roots.push(lead_git.repo_root.clone());
                roots.push(absolute_path(&spec.workdir, &lead_git.common_dir));
                if let Some(private_dir) = &lead_git.private_dir {
                    roots.push(absolute_path(&spec.workdir, private_dir));
                }
            } else {
                roots.push(spec.workdir.clone());
            }
        }
        SandboxKind::Reviewer => {}
    }
    if !spec.strict && spec.cache_dir.is_none() {
        for cache in [".cache", ".npm", ".cargo/registry", ".cargo/git"] {
            roots.push(spec.home.join(cache));
        }
        if spec.kind == SandboxKind::Lead {
            for cache in LEAD_BUILD_CACHES {
                roots.push(spec.home.join(cache));
            }
        }
    }
    roots.extend(spec.extra_writable.iter().cloned());
    if !spec.strict && spec.kind != SandboxKind::Checks {
        for item in &spec.state_dirs {
            match item {
                SandboxPath::Subpath(p) => roots.push(p.clone()),
                SandboxPath::Literal(_) => {}
                SandboxPath::Regex(pattern) => {
                    tracing::warn!(pattern, "regex de sandbox ignorada pelo Landlock")
                }
            }
        }
    }

    let mut write_dirs = Vec::new();
    let mut write_files = Vec::new();
    let mut write_denied: Vec<PathBuf> = HOME_BEHAVIOR_PATHS
        .iter()
        .map(|p| spec.home.join(p))
        .chain(std::iter::once(spec.data_dir.clone()))
        .collect();
    match spec.kind {
        SandboxKind::Lead => {}
        SandboxKind::Worker | SandboxKind::Reviewer | SandboxKind::Checks => {
            // No Landlock, a permissão de escrita inclui a de leitura: uma raiz gravável não pode
            // reabrir um caminho de leitura negada que esteja dentro dela.
            write_denied.extend(spec.deny_read.iter().cloned());
        }
    }
    if let Some(git) = &spec.git
        && spec.kind == SandboxKind::Worker
        && !git.unmanaged
    {
        write_denied.push(absolute_path(&spec.workdir, &git.common_dir));
    }
    // Lead: `hooks/` fica gravável no Linux. O Landlock não nega uma subpasta de uma raiz liberada;
    // liberar só os irmãos impediria criar arquivo na raiz do repositório e `index.lock` no `.git`.
    for root in roots {
        write_dirs.extend(cover(&root, &write_denied)?);
    }
    // Literal state paths grant access to the existing file only.
    if !spec.strict && spec.kind != SandboxKind::Checks {
        for item in &spec.state_dirs {
            if let SandboxPath::Literal(path) = item
                && path.is_file()
            {
                write_files.push(path.canonicalize()?);
            }
        }
    }
    if matches!(
        spec.kind,
        SandboxKind::Worker | SandboxKind::Reviewer | SandboxKind::Checks
    ) && let Some(git) = &spec.git
    {
        let common = absolute_path(&spec.workdir, &git.common_dir);
        if git.unmanaged {
            write_dirs.push(common);
        } else if spec.kind == SandboxKind::Worker {
            write_dirs.extend(git_landlock_paths(spec, git)?);
        }
    }
    // Reopen the worktree and git paths after the data_dir exclusion.
    if matches!(spec.kind, SandboxKind::Worker | SandboxKind::Checks) {
        if spec.project_scope.is_some() {
            for path in &spec.extra_writable {
                if path.starts_with(&spec.data_dir) && path.starts_with(&spec.workdir) {
                    write_dirs.extend(existing_canonical(path)?);
                }
            }
        } else if spec.workdir.starts_with(&spec.data_dir) && spec.workdir != spec.data_dir {
            write_dirs.extend(existing_canonical(&spec.workdir)?);
        }
        if let Some(git) = &spec.git
            && spec.kind == SandboxKind::Worker
        {
            if git.unmanaged {
                write_dirs.extend(existing_canonical(&absolute_path(
                    &spec.workdir,
                    &git.common_dir,
                ))?);
            } else {
                write_dirs.extend(git_landlock_paths(spec, git)?);
            }
        }
    }
    if let Some(cache) = &spec.cache_dir {
        write_dirs.extend(existing_canonical(cache)?);
    }
    // Uma regra de escrita Landlock concede também leitura, inclusive nas reaberturas.
    if spec.strict || spec.cache_dir.is_some() {
        let mut denied = spec.deny_read.clone();
        if spec.cache_dir.is_some() {
            denied.extend(
                SHARED_CACHES
                    .iter()
                    .chain(LEAD_BUILD_CACHES)
                    .map(|path| spec.home.join(path)),
            );
        }
        let mut filtered = Vec::new();
        for root in write_dirs.drain(..).chain(write_files.drain(..)) {
            filtered.extend(cover(&root, &denied)?);
        }
        write_dirs = filtered;
    }
    // Landlock directory rights cannot be attached to files. Coverage can produce either.
    let mut covered = Vec::new();
    for path in write_dirs.drain(..) {
        if path.is_file() || path == Path::new("/dev/null") {
            write_files.push(path);
        } else if path.is_dir() {
            covered.push(path);
        }
    }
    write_dirs = covered;
    dedup_paths(&mut write_dirs);
    dedup_paths(&mut write_files);
    dedup_paths(&mut read);
    Ok(LandlockRules {
        version: 1,
        read,
        write_dirs,
        write_files,
        deny_network,
        proxy_port,
    })
}

fn git_landlock_paths(
    spec: &SandboxSpec,
    git: &GitWriteSet,
) -> Result<Vec<PathBuf>, std::io::Error> {
    validate_git_write_set(git)?;
    let common = absolute_path(&spec.workdir, &git.common_dir);
    let mut paths = vec![
        common.join("objects"),
        common.join("worktrees").join(&git.worktree_name),
    ];
    let parent = git
        .branch
        .rsplit_once('/')
        .map_or(git.branch.as_str(), |(p, _)| p);
    paths.push(common.join("refs/heads").join(parent));
    paths.push(common.join("logs/refs/heads").join(parent));
    let mut existing = Vec::new();
    for p in paths {
        existing.extend(existing_canonical(&p)?);
    }
    Ok(existing)
}

fn absolute_path(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn cover(root: &Path, denied: &[PathBuf]) -> Result<Vec<PathBuf>, std::io::Error> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    let root = match root.canonicalize() {
        Ok(path) => path,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            tracing::debug!(
                path = %root.display(),
                %error,
                "raiz inacessível ao calcular cobertura Landlock"
            );
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let denied: Vec<PathBuf> = denied
        .iter()
        .filter_map(|p| canonical_or_nearest(p).ok())
        .collect();
    if denied.iter().any(|d| root == *d || root.starts_with(d)) {
        return Ok(Vec::new());
    }
    if !denied.iter().any(|d| d.starts_with(&root)) {
        return Ok(vec![root]);
    }
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            tracing::debug!(
                path = %root.display(),
                %error,
                "pasta inacessível ao calcular cobertura Landlock"
            );
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let mut result = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        // Uma permissão para um irmão não deve seguir um link para fora da raiz.
        if entry.file_type().is_ok_and(|kind| kind.is_symlink()) {
            continue;
        }
        let path = entry.path();
        let canonical = match path.canonicalize() {
            Ok(path) => path,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if denied
            .iter()
            .any(|d| d == &canonical || d.starts_with(&canonical))
        {
            // Links simbólicos não são seguidos: um `~/x -> /` faria a recursão não terminar.
            let is_dir = entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
            if is_dir
                && !denied
                    .iter()
                    .any(|d| canonical == *d || canonical.starts_with(d))
            {
                result.extend(cover(&canonical, &denied)?);
            }
        } else if !denied.iter().any(|d| canonical.starts_with(d)) {
            result.push(canonical);
        }
    }
    Ok(result)
}

fn existing_canonical(path: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    if path.exists() {
        Ok(vec![path.canonicalize()?])
    } else {
        Ok(Vec::new())
    }
}

fn dedup_paths(paths: &mut Vec<PathBuf>) {
    paths.sort();
    paths.dedup();
    let all = paths.clone();
    paths.retain(|path| {
        !all.iter()
            .any(|parent| parent != path && path.starts_with(parent))
    });
}

#[cfg(test)]
mod landlock_rule_tests {
    use super::*;
    use tempfile::TempDir;

    fn input(root: &Path) -> SandboxSpec {
        SandboxSpec {
            kind: SandboxKind::Worker,
            workdir: root.join("data/work"),
            git: None,
            lead_git: None,
            home: root.join("home"),
            tmp_dirs: vec![root.join("scratch")],
            state_dirs: vec![],
            extra_writable: vec![],
            deny_read: vec![root.join("home/.ssh")],
            deny_network: false,
            strict: false,
            proxy_port: None,
            cache_dir: None,
            project_scope: None,
            strict_read: Vec::new(),
            data_dir: root.join("data"),
        }
    }

    fn strict_fixture(root: &Path) -> SandboxSpec {
        let mut spec = input(root);
        spec.strict = true;
        spec.state_dirs
            .push(SandboxPath::Subpath(root.join("home/.codex")));
        spec.cache_dir = Some(root.join("data/cache/session"));
        spec.strict_read.push(root.join("allowed"));
        spec.strict_read.push(root.join("data/session/mcp.json"));
        for dir in [
            "data/work",
            "data/session",
            "data/cache/session",
            "data/cache/other",
            "allowed/Library/Keychains",
            "home/.cache",
            "home/.ssh",
            "home/.codex",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for path in [
            "allowed/example",
            "data/session/mcp.json",
            "data/session/pty.raw.log",
            "allowed/Library/Keychains/fake",
            "home/.cache/example",
            "home/.codex/auth.json",
            "data/cache/other/example",
        ] {
            std::fs::write(root.join(path), "fixture").unwrap();
        }
        spec
    }

    #[test]
    fn strict_read_cache_and_network_are_scoped() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut spec = strict_fixture(&root);
        for kind in [
            SandboxKind::Lead,
            SandboxKind::Worker,
            SandboxKind::Reviewer,
            SandboxKind::Checks,
        ] {
            spec.kind = kind;
            let rules = generate_landlock_rules(&spec).unwrap();
            assert!(rules.deny_network);
            assert_eq!(rules.proxy_port, None);
            assert!(rules.read.contains(&root.join("allowed")));
            assert!(rules.read.contains(&root.join("data/session/mcp.json")));
            assert!(
                !rules
                    .read
                    .iter()
                    .any(|p| root.join("data/session/pty.raw.log").starts_with(p))
            );
            assert!(rules.write_dirs.contains(&root.join("data/cache/session")));
            for path in ["data/cache/other", "home/.cache", "home/.ssh"] {
                assert!(
                    !rules
                        .read
                        .iter()
                        .chain(&rules.write_dirs)
                        .any(|grant| root.join(path).starts_with(grant))
                );
            }
            let profile = generate_profile(&spec).unwrap();
            assert!(profile.contains("(deny mach-lookup)"));
            assert_eq!(
                profile.contains("octryxd.sock"),
                matches!(kind, SandboxKind::Lead | SandboxKind::Worker)
            );
            assert!(profile.contains("(deny network*)"));
            assert!(!profile.contains(&format!(
                "(allow file-write* (subpath \"{}",
                root.join("home/.cache").display()
            )));
        }
        spec.proxy_port = Some(12345);
        assert_eq!(
            generate_landlock_rules(&spec).unwrap().proxy_port,
            Some(12345)
        );
        spec.deny_network = true;
        assert!(generate_landlock_rules(&spec).unwrap().proxy_port.is_none());
        assert!(!generate_profile(&spec).unwrap().contains("localhost:"));
        spec.proxy_port = Some(0);
        assert!(generate_landlock_rules(&spec).is_err());
        assert!(generate_profile(&spec).is_err());
        spec.proxy_port = None;
        spec.strict_read.push(PathBuf::from("/"));
        assert!(generate_landlock_rules(&spec).is_err());
        assert!(generate_profile(&spec).is_err());
    }

    #[test]
    fn session_cache_excludes_global_cache_even_in_adapter_state() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut spec = strict_fixture(&root);
        spec.strict = false;
        spec.state_dirs
            .push(SandboxPath::Subpath(root.join("home/.cache")));
        let rules = generate_landlock_rules(&spec).unwrap();
        assert!(rules.write_dirs.contains(&root.join("data/cache/session")));
        assert!(
            !rules
                .write_dirs
                .iter()
                .any(|grant| root.join("home/.cache").starts_with(grant))
        );
        let profile = generate_profile(&spec).unwrap();
        let cache_path = format!("(subpath \"{}\")", root.join("home/.cache").display());
        assert!(
            profile
                .rfind(&format!("(deny file-write* {cache_path}"))
                .unwrap()
                > profile
                    .rfind(&format!("(allow file-write* {cache_path}"))
                    .unwrap()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn strict_seatbelt_enforces_fake_files_and_proxy() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut spec = strict_fixture(&root);
        let _daemon =
            std::os::unix::net::UnixListener::bind(root.join("data/octryxd.sock")).unwrap();
        let _sibling =
            std::os::unix::net::UnixListener::bind(root.join("data/other.sock")).unwrap();
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        spec.proxy_port = Some(proxy.local_addr().unwrap().port());
        let profile = generate_profile(&spec).unwrap();
        let result = std::process::Command::new("/usr/bin/sandbox-exec")
            .env_clear()
            .env("HOME", &spec.home)
            .current_dir(&spec.workdir)
            .args(["-p", &profile, "/bin/sh", "-c", r#"
                set -e
                /bin/cat "$1/allowed/example" "$1/data/session/mcp.json"
                echo ok > "$1/data/cache/session/ok"
                echo ok > "$1/data/work/ok"
                for file in data/session/pty.raw.log allowed/Library/Keychains/fake home/.codex/auth.json home/.cache/example data/cache/other/example; do
                    if /bin/cat "$1/$file"; then exit 10; fi
                    if (echo bad > "$1/$file"); then exit 11; fi
                done
                /usr/bin/nc -z -w 2 127.0.0.1 "$2"
                if /usr/bin/nc -z -w 2 127.0.0.1 "$3"; then exit 12; fi
                /usr/bin/nc -U -w 1 "$1/data/octryxd.sock" </dev/null
                if /usr/bin/nc -U -w 1 "$1/data/other.sock" </dev/null; then exit 13; fi
                exit 0
            "#, "fixture"])
            .arg(&root)
            .arg(proxy.local_addr().unwrap().port().to_string())
            .arg(other.local_addr().unwrap().port().to_string())
            .output().unwrap();
        assert!(result.status.success(), "{result:?}");
    }

    #[test]
    fn landlock_read_covers_home_siblings_but_not_ssh() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("docs")).unwrap();
        let rules = generate_landlock_rules(&input(temp.path())).unwrap();
        assert!(
            rules
                .read
                .contains(&home.join("docs").canonicalize().unwrap())
        );
        assert!(!rules.read.iter().any(|p| {
            let denied = home.join(".ssh").canonicalize().unwrap();
            p == &denied || denied.starts_with(p)
        }));
    }

    #[test]
    fn landlock_state_cover_excludes_behavior_file() {
        let temp = TempDir::new().unwrap();
        let settings = temp.path().join("home/.claude/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, "{}").unwrap();
        std::fs::write(settings.parent().unwrap().join("state.db"), "x").unwrap();
        let mut spec = input(temp.path());
        spec.state_dirs.push(SandboxPath::Subpath(
            settings.parent().unwrap().to_path_buf(),
        ));
        let rules = generate_landlock_rules(&spec).unwrap();
        assert!(
            rules.write_files.contains(
                &settings
                    .parent()
                    .unwrap()
                    .join("state.db")
                    .canonicalize()
                    .unwrap()
            )
        );
        let denied = settings.canonicalize().unwrap();
        assert!(
            !rules
                .write_dirs
                .iter()
                .chain(&rules.write_files)
                .any(|p| { p == &denied || denied.starts_with(p) })
        );
    }

    #[test]
    fn landlock_reopens_worktree_inside_data_dir() {
        let temp = TempDir::new().unwrap();
        let worktree = temp.path().join("data/work");
        std::fs::create_dir_all(&worktree).unwrap();
        let rules = generate_landlock_rules(&input(temp.path())).unwrap();
        assert!(rules.write_dirs.contains(&worktree.canonicalize().unwrap()));
    }

    #[test]
    fn landlock_still_creates_files_at_worktree_root_and_does_not_deny_protected_paths() {
        // O Landlock não nega subpasta de raiz liberada: a proteção de F2 no Linux é a checagem
        // da entrega no daemon. A raiz do worktree continua inteira gravável.
        let temp = TempDir::new().unwrap();
        let worktree = temp.path().join("data/work");
        std::fs::create_dir_all(worktree.join(".claude")).unwrap();
        for kind in [SandboxKind::Worker, SandboxKind::Checks] {
            let mut spec = input(temp.path());
            spec.kind = kind;
            let rules = generate_landlock_rules(&spec).unwrap();
            assert!(
                rules.write_dirs.contains(&worktree.canonicalize().unwrap()),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn landlock_git_set_limits_branch_scope_and_unmanaged_opens_gitdir() {
        let temp = TempDir::new().unwrap();
        let gitdir = temp.path().join("repo/.git");
        for p in [
            "objects",
            "worktrees/w1",
            "refs/heads/octryx",
            "logs/refs/heads/octryx",
            "hooks",
        ] {
            std::fs::create_dir_all(gitdir.join(p)).unwrap();
        }
        std::fs::write(gitdir.join("config"), "").unwrap();
        std::fs::write(gitdir.join("packed-refs.lock"), "").unwrap();
        std::fs::write(gitdir.join("refs/heads/main"), "ref").unwrap();
        let mut spec = input(temp.path());
        spec.workdir = temp.path().join("repo/worktree");
        std::fs::create_dir_all(&spec.workdir).unwrap();
        spec.git = Some(GitWriteSet {
            common_dir: gitdir.clone(),
            worktree_name: "w1".into(),
            branch: "octryx/w1".into(),
            unmanaged: false,
            refs_parent_to_create: None,
        });
        let rules = generate_landlock_rules(&spec).unwrap();
        assert!(
            rules
                .write_dirs
                .contains(&gitdir.join("refs/heads/octryx").canonicalize().unwrap())
        );
        for denied in [
            gitdir.join("refs/heads/main"),
            gitdir.join("refs/heads"),
            gitdir.join("hooks"),
            gitdir.join("config"),
            gitdir.join("packed-refs.lock"),
        ] {
            let denied = denied.canonicalize().unwrap();
            assert!(
                !rules
                    .write_dirs
                    .iter()
                    .chain(&rules.write_files)
                    .any(|p| { p == &denied || denied.starts_with(p) })
            );
        }
        spec.git.as_mut().unwrap().unmanaged = true;
        let open = generate_landlock_rules(&spec).unwrap();
        // Pode vir coberto por um ancestral gravável (no Linux o tempdir fica sob `/tmp`).
        let gitdir = gitdir.canonicalize().unwrap();
        assert!(open.write_dirs.iter().any(|p| gitdir.starts_with(p)));
    }

    #[test]
    fn landlock_gitdir_under_writable_tmp_root_is_denied_except_branch_set() {
        let temp = TempDir::new().unwrap();
        let tmp_root = temp.path().join("tmp");
        let gitdir = tmp_root.join("repo/.git");
        for p in [
            "objects",
            "worktrees/w1",
            "refs/heads/octryx",
            "logs/refs/heads/octryx",
            "hooks",
        ] {
            std::fs::create_dir_all(gitdir.join(p)).unwrap();
        }
        std::fs::write(gitdir.join("config"), "").unwrap();
        std::fs::write(gitdir.join("refs/heads/main"), "ref").unwrap();
        std::fs::write(gitdir.join("packed-refs.lock"), "").unwrap();
        let workdir = tmp_root.join("repo/worktree");
        std::fs::create_dir_all(&workdir).unwrap();
        let mut spec = input(temp.path());
        spec.tmp_dirs = vec![tmp_root.clone()];
        spec.data_dir = tmp_root.join("data");
        spec.workdir = workdir;
        spec.git = Some(GitWriteSet {
            common_dir: gitdir.clone(),
            worktree_name: "w1".into(),
            branch: "octryx/w1".into(),
            unmanaged: false,
            refs_parent_to_create: None,
        });
        let rules = generate_landlock_rules(&spec).unwrap();
        assert!(
            rules
                .write_dirs
                .contains(&gitdir.join("refs/heads/octryx").canonicalize().unwrap())
        );
        for denied in [
            gitdir.join("refs/heads/main"),
            gitdir.join("config"),
            gitdir.join("hooks"),
            gitdir.join("packed-refs.lock"),
        ] {
            let denied = denied.canonicalize().unwrap();
            assert!(
                !rules
                    .write_dirs
                    .iter()
                    .chain(&rules.write_files)
                    .any(|p| p == &denied || denied.starts_with(p))
            );
        }
    }

    #[test]
    fn landlock_cover_handles_missing_denied_paths_broken_symlinks_and_unreadable_dirs() {
        use crate::Adapter;

        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".config")).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/.credentials.json"), "fake-cred").unwrap();
        std::fs::write(home.join(".claude/state.json"), "{}").unwrap();
        std::fs::write(home.join(".claude.json"), "{}").unwrap();
        std::fs::write(home.join("vizinho.txt"), "ok").unwrap();
        std::fs::write(home.join(".config/other.txt"), "ok").unwrap();
        // Symlink quebrado dentro de uma pasta que `cover` percorre.
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            temp.path().join("nao-existe"),
            home.join(".config/broken-link"),
        )
        .unwrap();
        // Links para a raiz e para o próprio HOME não podem fazer a cobertura girar para sempre.
        #[cfg(unix)]
        for (target, link) in [
            (Path::new("/"), "raiz"),
            (home.as_path(), "casa"),
            (temp.path(), "acima"),
        ] {
            std::os::unix::fs::symlink(target, home.join(link)).unwrap();
        }
        // Subpasta sem permissão de leitura contendo um caminho negado ausente.
        let locked = home.join(".config/locked");
        std::fs::create_dir_all(&locked).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        }

        let claude = crate::ClaudeAdapter::new();
        let mut spec = input(temp.path());
        spec.home = home.clone();
        spec.state_dirs = claude.sandbox_state_dirs(&home);
        spec.deny_read = resolve_deny_read(
            SandboxKind::Worker,
            &home,
            Some(&claude),
            &[],
            &["~/.config/locked/secret".to_string(), "~/.kube".to_string()],
            &[],
        );

        let rules = generate_landlock_rules(&spec).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700));
        }

        let covers = |list: &[PathBuf], target: &Path| {
            let target = target.canonicalize().unwrap();
            list.iter().any(|p| p == &target || target.starts_with(p))
        };
        assert!(covers(&rules.read, &home.join(".claude/.credentials.json")));
        assert!(covers(&rules.read, &home.join(".claude.json")));
        assert!(covers(&rules.read, &home.join("vizinho.txt")));
        assert!(covers(&rules.read, &home.join(".config/other.txt")));
        assert!(
            covers(&rules.write_dirs, &home.join(".claude/.credentials.json"))
                || covers(&rules.write_files, &home.join(".claude/.credentials.json"))
        );
    }

    #[test]
    fn landlock_writable_root_does_not_reopen_denied_reads() {
        let temp = TempDir::new().unwrap();
        let mut spec = input(temp.path());
        let config = spec.home.join(".config");
        std::fs::create_dir_all(config.join("gh")).unwrap();
        std::fs::create_dir_all(config.join("app")).unwrap();
        std::fs::write(config.join("gh/hosts.yml"), "example").unwrap();
        spec.extra_writable = vec![config.clone()];
        spec.deny_read = vec![config.join("gh")];
        let rules = generate_landlock_rules(&spec).unwrap();
        let denied = config.join("gh/hosts.yml").canonicalize().unwrap();
        for list in [&rules.read, &rules.write_dirs, &rules.write_files] {
            assert!(
                !list.iter().any(|path| denied.starts_with(path)),
                "{list:?}"
            );
        }
        assert!(
            rules
                .write_dirs
                .contains(&config.join("app").canonicalize().unwrap())
        );
    }

    #[test]
    fn landlock_rules_round_trip_json_and_reviewer_has_no_worktree() {
        let temp = TempDir::new().unwrap();
        let mut spec = input(temp.path());
        std::fs::create_dir_all(&spec.workdir).unwrap();
        spec.kind = SandboxKind::Reviewer;
        let rules = generate_landlock_rules(&spec).unwrap();
        assert_eq!(
            serde_json::from_str::<LandlockRules>(&serde_json::to_string(&rules).unwrap()).unwrap(),
            rules
        );
        assert!(
            !rules
                .write_dirs
                .contains(&spec.workdir.canonicalize().unwrap())
        );
    }

    #[test]
    fn landlock_rules_deny_network_only_for_checks_and_defaults_false_for_legacy_json() {
        let temp = TempDir::new().unwrap();
        let mut checks = input(temp.path());
        checks.kind = SandboxKind::Checks;
        checks.deny_network = true;
        let rules = generate_landlock_rules(&checks).unwrap();
        assert_eq!(rules.version, 1);
        assert!(rules.deny_network);
        assert_eq!(
            serde_json::from_str::<LandlockRules>(&serde_json::to_string(&rules).unwrap()).unwrap(),
            rules
        );

        checks.deny_network = false;
        assert!(!generate_landlock_rules(&checks).unwrap().deny_network);

        for kind in [SandboxKind::Worker, SandboxKind::Reviewer] {
            let mut spec = input(temp.path());
            spec.kind = kind;
            spec.deny_network = true;
            assert!(
                !generate_landlock_rules(&spec).unwrap().deny_network,
                "{kind:?} nunca deve receber deny_network"
            );
        }

        let legacy: LandlockRules =
            serde_json::from_str(r#"{"version":1,"read":[],"write_dirs":[],"write_files":[]}"#)
                .unwrap();
        assert_eq!(legacy.version, 1);
        assert!(!legacy.deny_network);
    }

    #[test]
    fn lead_landlock_rules_cover_repo_git_caches_and_lead_writable_without_deny_read() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let home = root.join("home");
        let repo = root.join("repo");
        let git_common = repo.join(".git");
        let worktree = root.join("wt");
        let git_private = git_common.join("worktrees/wt");
        let extra = root.join("extra-writable");
        let data = root.join("data");
        for p in [
            repo.join("sub"),
            git_common.join("objects"),
            git_common.join("hooks"),
            git_private.clone(),
            worktree.join("sub"),
            home.join(".ssh"),
            home.join(".claude"),
            home.join(".gradle/caches"),
            home.join(".m2/repository"),
            home.join("go/pkg/mod"),
            home.join(".bun/install/cache"),
            home.join(".yarn/berry/cache"),
            home.join("Library/pnpm/store"),
            home.join(".local/share/pnpm/store"),
            extra.clone(),
            data.clone(),
        ] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(home.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(home.join(".claude/state.db"), "x").unwrap();

        let lead_spec = SandboxSpec {
            kind: SandboxKind::Lead,
            workdir: worktree.join("sub"),
            git: None,
            lead_git: Some(LeadGitDirs {
                repo_root: worktree.clone(),
                common_dir: git_common.clone(),
                private_dir: Some(git_private.clone()),
            }),
            home: home.clone(),
            tmp_dirs: vec![],
            state_dirs: vec![SandboxPath::Subpath(home.join(".claude"))],
            extra_writable: vec![extra.clone()],
            deny_read: vec![home.join(".ssh")],
            deny_network: true,
            strict: false,
            proxy_port: None,
            cache_dir: None,
            project_scope: None,
            strict_read: Vec::new(),
            data_dir: data.clone(),
        };
        let rules = generate_landlock_rules(&lead_spec).unwrap();
        assert!(!rules.deny_network);
        // Leitura liberada inclusive para .ssh.
        assert_eq!(rules.read, vec![PathBuf::from("/")]);
        let covers = |target: &Path| {
            let target = target.canonicalize().unwrap();
            rules
                .write_dirs
                .iter()
                .chain(&rules.write_files)
                .any(|p| p == &target || target.starts_with(p))
        };
        assert!(covers(&worktree));
        assert!(covers(&git_common.join("objects")));
        assert!(covers(&git_private));
        assert!(covers(&extra));
        assert!(covers(&home.join(".claude/state.db")));
        for cache in LEAD_BUILD_CACHES {
            if !cache.starts_with(".gradle/") || *cache == ".gradle/caches" {
                assert!(covers(&home.join(cache)), "cache faltando: {cache}");
            }
        }
        assert!(!covers(&data));
        assert!(!covers(&home.join(".claude/settings.json")));

        // Repositório comum: a raiz e o `.git` inteiros, para criar arquivos novos nos dois.
        let mut comum = lead_spec;
        comum.workdir = repo.clone();
        comum.lead_git = Some(LeadGitDirs {
            repo_root: repo.clone(),
            common_dir: git_common,
            private_dir: None,
        });
        let rules = generate_landlock_rules(&comum).unwrap();
        assert!(rules.write_dirs.contains(&repo.canonicalize().unwrap()));
    }
}

fn git_write_paths(
    spec: &SandboxSpec,
    git: &GitWriteSet,
) -> Result<Vec<(PathBuf, bool)>, std::io::Error> {
    if git.unmanaged {
        return Ok(vec![(git.common_dir.clone(), false)]);
    }
    validate_git_write_set(git)?;
    let common_dir = if git.common_dir.is_absolute() {
        git.common_dir.clone()
    } else {
        spec.workdir.join(&git.common_dir)
    };
    let mut paths = vec![
        (common_dir.join("objects"), false),
        (common_dir.join("worktrees").join(&git.worktree_name), false),
    ];
    // Git 2.44 opens this lock during a commit's ref transaction, even with automatic
    // maintenance disabled. Keep `packed-refs` itself denied: a worker can leave this
    // lock orphaned and stall later ref operations until it is removed, but cannot move refs.
    paths.push((common_dir.join("packed-refs.lock"), true));
    // Com as refs compactadas (`git gc`/`pack-refs` no repositório do humano), as pastas da
    // branch (`refs/heads/octryx/`, `logs/refs/heads/octryx/`) podem não existir. Libera só a
    // criação de cada pasta-pai (literal): os outros arquivos dentro delas continuam negados.
    let components: Vec<&str> = git.branch.split('/').collect();
    for depth in 1..components.len() {
        let parent = components[..depth].join("/");
        paths.push((common_dir.join("refs/heads").join(&parent), true));
        paths.push((common_dir.join("logs/refs/heads").join(&parent), true));
    }
    if let Some(parent) = &git.refs_parent_to_create {
        paths.push((
            if parent.is_absolute() {
                parent.clone()
            } else {
                common_dir.join(parent)
            },
            false,
        ));
    }
    paths.extend([
        (common_dir.join("refs/heads").join(&git.branch), true),
        (
            common_dir
                .join("refs/heads")
                .join(format!("{}.lock", git.branch)),
            true,
        ),
        (common_dir.join("logs/refs/heads").join(&git.branch), true),
    ]);
    Ok(paths)
}

fn push_allow_within_data_dir(
    out: &mut String,
    data_dir: &Path,
    path: &Path,
    literal: bool,
) -> Result<(), std::io::Error> {
    let data_dir = canonical_or_nearest(data_dir)?;
    let path = canonical_or_nearest(path)?;
    if path != data_dir && path.starts_with(&data_dir) {
        push_allow(out, &path, literal)?;
    }
    Ok(())
}

fn validate_git_write_set(git: &GitWriteSet) -> Result<(), std::io::Error> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "GitWriteSet contém branch ou worktree_name inválido",
        )
    };
    if git.branch.split('/').any(|part| {
        part.is_empty()
            || part == "."
            || part == ".."
            || part.starts_with('.')
            || part.ends_with('.')
            || part.ends_with(".lock")
            || part.contains([' ', '~', '^', ':', '?', '*', '[', '\\'])
    }) || git.worktree_name.is_empty()
        || git.worktree_name == "."
        || git.worktree_name == ".."
        || git.worktree_name.contains(['/', '\\'])
    {
        return Err(invalid());
    }
    Ok(())
}

/// Caminhos padrão que o sandbox impede de ler, relativos ao `HOME` fornecido.
#[must_use]
pub fn default_deny_read(home: &Path) -> Vec<PathBuf> {
    octryx_core::config::DEFAULT_SANDBOX_DENY_READ
        .iter()
        .map(|path| home.join(path))
        .collect()
}

/// Expande `~` e `~/` contra o `HOME` informado.
#[must_use]
pub fn expand_home_path(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.join(rest);
    }
    PathBuf::from(path)
}

/// Calcula a lista final de leituras negadas, compartilhada por Seatbelt e Landlock (EXEC-017, T8).
///
/// - Inclui todos os caminhos de `configured_deny_read` (expandidos contra `home`).
/// - Inclui todas as credenciais conhecidas de harness, mesmo quando o usuário define
///   `sandbox_deny_read`.
/// - Para `Worker` e `Reviewer`, retira as credenciais do próprio `adapter` e as que ficam
///   sob `extra_writable` (expandido contra `home`). Para `Checks`, todas ficam negadas.
/// - `allow_read` retira da lista final o caminho exato, após expandir `~`, tanto do padrão
///   quanto das credenciais de harness.
#[must_use]
pub fn resolve_deny_read(
    kind: SandboxKind,
    home: &Path,
    adapter: Option<&dyn crate::Adapter>,
    extra_writable: &[String],
    configured_deny_read: &[String],
    allow_read: &[String],
) -> Vec<PathBuf> {
    if kind == SandboxKind::Lead {
        return Vec::new();
    }
    let allow: Vec<PathBuf> = allow_read
        .iter()
        .map(|path| expand_home_path(path, home))
        .collect();
    let writable: Vec<PathBuf> = match kind {
        SandboxKind::Lead => return Vec::new(),
        SandboxKind::Worker | SandboxKind::Reviewer => extra_writable
            .iter()
            .map(|path| expand_home_path(path, home))
            .collect(),
        SandboxKind::Checks => Vec::new(),
    };
    let own_credentials: &[&str] = match kind {
        SandboxKind::Lead => return Vec::new(),
        SandboxKind::Worker | SandboxKind::Reviewer => {
            adapter.map_or(&[], crate::Adapter::credential_paths)
        }
        SandboxKind::Checks => &[],
    };

    let mut result = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !allow.iter().any(|allowed| allowed == &path) && !result.contains(&path) {
            result.push(path);
        }
    };

    for path in configured_deny_read {
        push_unique(expand_home_path(path, home));
    }
    for rel in crate::all_harness_credential_paths() {
        if own_credentials.contains(&rel) {
            continue;
        }
        let full = home.join(rel);
        if writable.iter().any(|dir| full.starts_with(dir)) {
            continue;
        }
        push_unique(full);
    }
    result
}

fn push_allow(out: &mut String, path: &Path, literal: bool) -> Result<(), std::io::Error> {
    let path = canonical_or_nearest(path)?;
    let filter = if literal { "literal" } else { "subpath" };
    out.push_str(&format!(
        "(allow file-write* ({filter} \"{}\"))\n",
        sbpl_escape(&path.to_string_lossy())
    ));
    Ok(())
}

fn push_deny(out: &mut String, path: &Path) -> Result<(), std::io::Error> {
    let path = canonical_or_nearest(path)?;
    out.push_str(&format!(
        "(deny file-write* (subpath \"{}\"))\n",
        sbpl_escape(&path.to_string_lossy())
    ));
    Ok(())
}

/// Nega escrita à config de agente do worktree (existente ou não). Renomear ou remover um
/// diretório-pai (`mv .claude x`) também é negado, junto com o worktree e seus ancestrais,
/// mas criar outros arquivos dentro deles não. O Landlock não tem equivalente: lá vale só a
/// checagem da entrega no daemon (D53).
fn push_protected_worktree_denies(out: &mut String, workdir: &Path) -> Result<(), std::io::Error> {
    let root = canonical_or_nearest(workdir)?;
    for rel in PROTECTED_WORKTREE_PATHS {
        push_deny(out, &root.join(rel))?;
    }
    let mut literal_dirs: Vec<PathBuf> = root.ancestors().map(Path::to_path_buf).collect();
    literal_dirs.extend(protected_parent_dirs().into_iter().map(|d| root.join(d)));
    for dir in literal_dirs {
        if dir.parent().is_none() {
            continue;
        }
        out.push_str(&format!(
            "(deny file-write-unlink (literal \"{}\"))\n",
            sbpl_escape(&dir.to_string_lossy())
        ));
    }
    Ok(())
}

fn push_read_deny(out: &mut String, path: &Path) -> Result<(), std::io::Error> {
    let path = canonical_or_nearest(path)?;
    out.push_str(&format!(
        "(deny file-read* (subpath \"{}\"))\n",
        sbpl_escape(&path.to_string_lossy())
    ));
    Ok(())
}

/// `#"..."` é literal bruto no SBPL: as barras invertidas vão como estão (duplicá-las casaria
/// uma barra literal). Aspas não cabem num literal bruto, então o padrão com `"` é descartado.
fn push_regex_allow(out: &mut String, pattern: &str) {
    if pattern.contains('"') {
        tracing::warn!(pattern, "regex de sandbox com aspas descartada");
        return;
    }
    out.push_str(&format!("(allow file-write* (regex #\"{pattern}\"))\n"));
}

fn regex_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        if "\\.^$|()[]{}*+?".contains(ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

/// Regra SBPL para `~/.claude.json` e arquivos temporários irmãos, sem liberar o restante do HOME.
pub fn claude_json_state_regex(home: &Path) -> Result<String, std::io::Error> {
    let home = canonical_or_nearest(home)?;
    Ok(format!(
        "^{}/\\.claude\\.json(\\.[^/]*)?$",
        regex_escape(&home.to_string_lossy())
    ))
}

fn canonical_or_nearest(path: &Path) -> Result<PathBuf, std::io::Error> {
    if let Ok(canonical) = path.canonicalize() {
        return Ok(canonical);
    }
    let mut ancestor = path;
    let mut suffix = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("nenhum ancestral existente para {}", path.display()),
            ));
        };
        suffix.push(name.to_os_string());
        ancestor = ancestor.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "caminho sem ancestral existente",
            )
        })?;
    }
    let mut result = ancestor.canonicalize()?;
    for component in suffix.into_iter().rev() {
        result.push(component);
    }
    Ok(result)
}

fn sbpl_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn spec(root: &Path) -> SandboxSpec {
        SandboxSpec {
            kind: SandboxKind::Worker,
            workdir: root.join("work"),
            git: None,
            lead_git: None,
            home: root.join("home"),
            tmp_dirs: vec![root.join("tmp")],
            state_dirs: vec![SandboxPath::Subpath(root.join("home/.claude"))],
            extra_writable: Vec::new(),
            deny_read: default_deny_read(&root.join("home")),
            deny_network: false,
            strict: false,
            proxy_port: None,
            cache_dir: None,
            project_scope: None,
            strict_read: Vec::new(),
            data_dir: root.join("data"),
        }
    }

    #[test]
    fn profile_sections_are_ordered_and_data_dir_is_denied_after_allows() {
        let temp = TempDir::new().unwrap();
        let data_dir = temp.path().join("data");
        let workdir = data_dir.join("worktrees/a");
        std::fs::create_dir_all(&workdir).unwrap();
        let mut input = spec(temp.path());
        input.data_dir = data_dir.clone();
        input.workdir = workdir.clone();
        let profile = generate_profile(&input).unwrap();
        let global_deny = profile.find("(deny file-write*)").unwrap();
        let work_allow = format!(
            "(allow file-write* (subpath \"{}\"))",
            canonical_or_nearest(&workdir).unwrap().display()
        );
        let work_allow_rule = work_allow;
        let behavior_deny = profile.find(".claude/settings.json").unwrap();
        let data_deny = format!(
            "(deny file-write* (subpath \"{}\"))",
            canonical_or_nearest(&data_dir).unwrap().display()
        );
        let data_deny = profile.find(&data_deny).unwrap();
        let work_allow = data_deny + profile[data_deny..].find(&work_allow_rule).unwrap();
        let read_deny = profile.find("(deny file-read*").unwrap();
        assert!(global_deny < behavior_deny && behavior_deny < data_deny);
        assert!(data_deny < work_allow && work_allow < read_deny);
    }

    #[test]
    fn profile_escapes_quotes_and_backslashes() {
        let temp = TempDir::new().unwrap();
        let mut input = spec(temp.path());
        input.extra_writable.push(temp.path().join("a\"b\\c"));
        let profile = generate_profile(&input).unwrap();
        assert!(profile.contains("a\\\"b\\\\c"), "{profile}");
    }

    #[test]
    fn kiro_profile_denies_behavior_paths_but_allows_session_state() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".kiro/sessions")).unwrap();
        let mut input = spec(temp.path());
        input.home = home.clone();
        input
            .state_dirs
            .push(SandboxPath::Subpath(home.join(".kiro")));
        let profile = generate_profile(&input).unwrap();
        for denied in [home.join(".kiro/settings"), home.join(".kiro/agents")] {
            assert!(
                profile.contains(&format!(
                    "(deny file-write* (subpath \"{}\"))",
                    canonical_or_nearest(&denied).unwrap().display()
                )),
                "{}",
                denied.display()
            );
        }
        assert!(profile.contains(&format!(
            "(allow file-write* (subpath \"{}\"))",
            canonical_or_nearest(&home.join(".kiro")).unwrap().display()
        )));
        assert!(!profile.contains(&format!(
            "(deny file-write* (subpath \"{}\"))",
            canonical_or_nearest(&home.join(".kiro/sessions")).unwrap().display()
        )));
    }

    #[test]
    fn profile_canonicalizes_existing_and_missing_paths() {
        let temp = TempDir::new().unwrap();
        let existing = temp.path().join("existing");
        std::fs::create_dir(&existing).unwrap();
        let missing = existing.join("not-created/child");
        let mut input = spec(temp.path());
        input
            .extra_writable
            .extend([existing.clone(), missing.clone()]);
        let profile = generate_profile(&input).unwrap();
        assert!(profile.contains(&existing.canonicalize().unwrap().display().to_string()));
        assert!(profile.contains(&format!(
            "{}/not-created/child",
            existing.canonicalize().unwrap().display()
        )));
        #[cfg(target_os = "macos")]
        assert_eq!(
            canonical_or_nearest(Path::new("/tmp")).unwrap().as_path(),
            Path::new("/private/tmp")
        );
    }

    #[test]
    fn git_write_set_rejects_path_traversal() {
        let temp = TempDir::new().unwrap();
        let mut input = spec(temp.path());
        input.git = Some(GitWriteSet {
            common_dir: temp.path().join(".git"),
            worktree_name: "worktree".into(),
            branch: "../../main".into(),
            unmanaged: false,
            refs_parent_to_create: None,
        });
        assert_eq!(
            generate_profile(&input).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn reviewer_omits_workdir_and_checks_omit_state_dirs() {
        let temp = TempDir::new().unwrap();
        let mut input = spec(temp.path());
        input.kind = SandboxKind::Reviewer;
        let reviewer = generate_profile(&input).unwrap();
        let workdir_rule = format!(
            "(allow file-write* (subpath \"{}\"))",
            canonical_or_nearest(&input.workdir).unwrap().display()
        );
        assert!(!reviewer.contains(&workdir_rule));
        input.kind = SandboxKind::Checks;
        let checks = generate_profile(&input).unwrap();
        let SandboxPath::Subpath(state_dir) = &input.state_dirs[0] else {
            panic!("spec de teste deve usar state subpath");
        };
        let state_rule = format!(
            "(allow file-write* (subpath \"{}\"))",
            canonical_or_nearest(state_dir).unwrap().display()
        );
        assert!(!checks.contains(&state_rule));
    }

    #[test]
    fn deny_read_defaults_to_sensitive_home_paths() {
        let home = Path::new("/tmp/example-home");
        assert_eq!(
            default_deny_read(home),
            [
                "/tmp/example-home/.ssh",
                "/tmp/example-home/.aws",
                "/tmp/example-home/.gnupg",
                "/tmp/example-home/.netrc",
                "/tmp/example-home/.config/gh",
                "/tmp/example-home/.kube",
                "/tmp/example-home/.docker/config.json",
                "/tmp/example-home/.npmrc",
                "/tmp/example-home/.git-credentials",
                "/tmp/example-home/.cargo/credentials.toml",
            ]
            .map(PathBuf::from)
        );
    }

    #[test]
    fn default_deny_read_matches_octryx_config_default() {
        let home = Path::new("/tmp/example-home");
        let from_config: Vec<PathBuf> = octryx_core::OctryxConfig::default()
            .policy
            .sandbox_deny_read
            .iter()
            .map(|p| expand_home_path(p, home))
            .collect();
        assert_eq!(default_deny_read(home), from_config);
    }

    #[test]
    fn resolve_deny_read_for_each_adapter_denies_others_and_never_own() {
        use crate::{Adapter, AntigravityAdapter, ClaudeAdapter, CodexAdapter, KiroAdapter};

        let home = Path::new("/tmp/example-home");
        let cfg_deny = octryx_core::OctryxConfig::default()
            .policy
            .sandbox_deny_read;
        let all_creds: Vec<PathBuf> = crate::all_harness_credential_paths()
            .into_iter()
            .map(|rel| home.join(rel))
            .collect();
        assert!(all_creds.contains(&home.join(".claude/.credentials.json")));
        assert!(all_creds.contains(&home.join(".claude.json")));
        assert!(all_creds.contains(&home.join(".codex/auth.json")));
        assert!(all_creds.contains(&home.join(".gemini/oauth_creds.json")));
        assert!(all_creds.contains(&home.join(".gemini/antigravity-cli/antigravity-oauth-token")));
        assert!(all_creds.contains(&home.join(".kiro/secrets.json")));
        assert!(
            all_creds.contains(&home.join("Library/Application Support/kiro-cli/data.sqlite3"))
        );
        assert!(
            all_creds.contains(&home.join("Library/Application Support/kiro-cli/data.sqlite3-wal"))
        );
        assert!(
            all_creds.contains(&home.join("Library/Application Support/kiro-cli/data.sqlite3-shm"))
        );
        assert!(all_creds.contains(&home.join(".local/share/kiro-cli/data.sqlite3")));
        assert!(all_creds.contains(&home.join(".local/share/kiro-cli/data.sqlite3-wal")));
        assert!(all_creds.contains(&home.join(".local/share/kiro-cli/data.sqlite3-shm")));
        assert!(all_creds.contains(&home.join(".config/cursor/auth.json")));
        assert!(all_creds.contains(&home.join(".grok/auth.json")));

        let adapters: Vec<Box<dyn Adapter>> = vec![
            Box::new(ClaudeAdapter::new()),
            Box::new(CodexAdapter::new()),
            Box::new(AntigravityAdapter::new()),
            Box::new(KiroAdapter::new()),
        ];

        for kind in [SandboxKind::Worker, SandboxKind::Reviewer] {
            for adapter in &adapters {
                let resolved =
                    resolve_deny_read(kind, home, Some(adapter.as_ref()), &[], &cfg_deny, &[]);
                let own: Vec<PathBuf> = adapter
                    .credential_paths()
                    .iter()
                    .map(|rel| home.join(rel))
                    .collect();
                for path in &own {
                    assert!(
                        !resolved.contains(path),
                        "{kind:?} {}: própria credencial foi negada: {}",
                        adapter.id(),
                        path.display()
                    );
                }
                for cred in &all_creds {
                    if !own.contains(cred) {
                        assert!(
                            resolved.contains(cred),
                            "{kind:?} {}: credencial de outro harness não foi negada: {}",
                            adapter.id(),
                            cred.display()
                        );
                    }
                }
                for base in default_deny_read(home) {
                    assert!(resolved.contains(&base), "faltou padrão {}", base.display());
                }
            }
        }
    }

    #[test]
    fn resolve_deny_read_for_generic_profile_respects_sandbox_writable() {
        let home = Path::new("/tmp/example-home");
        let cfg_deny = vec!["~/.ssh".to_string()];
        let writable = vec!["~/.config/cursor".to_string(), "~/.claude".to_string()];
        let resolved =
            resolve_deny_read(SandboxKind::Worker, home, None, &writable, &cfg_deny, &[]);
        assert!(!resolved.contains(&home.join(".config/cursor/auth.json")));
        assert!(!resolved.contains(&home.join(".claude/.credentials.json")));
        // `.claude.json` é irmão de `~/.claude`, não filho.
        assert!(resolved.contains(&home.join(".claude.json")));
        assert!(resolved.contains(&home.join(".grok/auth.json")));
        assert!(resolved.contains(&home.join(".codex/auth.json")));
        // Mesmo com `sandbox_deny_read` sobrescrito pelo usuário, as credenciais entram.
        assert!(resolved.contains(&home.join(".ssh")));
        assert!(!resolved.contains(&home.join(".npmrc")));
    }

    #[test]
    fn resolve_deny_read_for_checks_denies_all_credentials_and_allow_read_matches_exact_path() {
        use crate::ClaudeAdapter;

        let home = Path::new("/tmp/example-home");
        let cfg_deny = octryx_core::OctryxConfig::default()
            .policy
            .sandbox_deny_read;
        let allow_read = vec![
            "~/.npmrc".to_string(),
            "~/.codex/auth.json".to_string(),
            "~/.config/gh/hosts.yml".to_string(),
        ];
        let claude = ClaudeAdapter::new();
        let writable = vec!["~/.config/cursor".to_string()];
        let checks = resolve_deny_read(
            SandboxKind::Checks,
            home,
            Some(&claude),
            &writable,
            &cfg_deny,
            &allow_read,
        );
        // Checks ignora adapter e sandbox_writable.
        assert!(checks.contains(&home.join(".claude/.credentials.json")));
        assert!(checks.contains(&home.join(".claude.json")));
        assert!(checks.contains(&home.join(".config/cursor/auth.json")));
        assert!(checks.contains(&home.join(".grok/auth.json")));
        // sandbox_allow_read remove exatamente o caminho pedido (padrão e credencial).
        assert!(!checks.contains(&home.join(".npmrc")));
        assert!(!checks.contains(&home.join(".codex/auth.json")));
        // Liberar um arquivo interno não remove a pasta pai da negação.
        assert!(checks.contains(&home.join(".config/gh")));
        assert!(checks.contains(&home.join(".cargo/credentials.toml")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_denies_sensitive_and_other_harness_reads_but_allows_own_allowed_and_neighbor() {
        use crate::{Adapter, ClaudeAdapter};

        let temp = tempfile::Builder::new()
            .prefix("octryx-deny-read-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        let home = root.join("home");
        let work = root.join("work");
        let data = root.join("data");
        let tmp = root.join("tmp");
        for path in [&home, &work, &data, &tmp] {
            std::fs::create_dir_all(path).unwrap();
        }
        let default_files = [
            ".ssh/id_example",
            ".aws/credentials",
            ".gnupg/secring",
            ".netrc",
            ".config/gh/hosts.yml",
            ".kube/config",
            ".docker/config.json",
            ".npmrc",
            ".git-credentials",
            ".cargo/credentials.toml",
        ];
        let cred_files = crate::all_harness_credential_paths();
        for rel in default_files.iter().chain(cred_files.iter()) {
            let full = home.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, "example-secret").unwrap();
        }
        let neighbor = home.join("vizinho.txt");
        std::fs::write(&neighbor, "example-ok").unwrap();

        let claude = ClaudeAdapter::new();
        let cfg_deny = octryx_core::OctryxConfig::default()
            .policy
            .sandbox_deny_read;
        let allow_read = vec!["~/.npmrc".to_string()];

        // 1. Worker Claude com ~/.npmrc liberado.
        let mut worker_spec = spec(root);
        worker_spec.kind = SandboxKind::Worker;
        worker_spec.home = home.clone();
        worker_spec.workdir = work.clone();
        worker_spec.data_dir = data.clone();
        worker_spec.tmp_dirs = vec![tmp.clone()];
        worker_spec.state_dirs = claude.sandbox_state_dirs(&home);
        worker_spec.deny_read = resolve_deny_read(
            SandboxKind::Worker,
            &home,
            Some(&claude),
            &[],
            &cfg_deny,
            &allow_read,
        );
        let worker_profile = root.join("worker-deny.sb");
        std::fs::write(&worker_profile, generate_profile(&worker_spec).unwrap()).unwrap();
        let mut worker_script = String::from("set -e\n");
        for rel in [
            ".claude/.credentials.json",
            ".claude.json",
            ".npmrc",
            "vizinho.txt",
        ] {
            worker_script.push_str(&format!("cat '{}' >/dev/null\n", home.join(rel).display()));
        }
        for rel in default_files.iter().chain(cred_files.iter()) {
            if matches!(
                *rel,
                ".claude/.credentials.json" | ".claude.json" | ".claude/backups" | ".npmrc"
            ) {
                continue;
            }
            worker_script.push_str(&format!(
                "if cat '{}' >/dev/null 2>&1; then echo 'LEU {}' >&2; exit 41; fi\n",
                home.join(rel).display(),
                rel
            ));
        }
        let status = run_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                worker_profile.to_str().unwrap(),
                "/bin/sh",
                "-c",
                &worker_script,
            ]),
            std::time::Duration::from_secs(10),
        );
        assert!(
            status.success(),
            "worker sandbox-exec terminou com {status}"
        );

        // 2. Checks sem liberações: nega todas as credenciais e padrões, mas lê vizinho.
        let mut checks_spec = spec(root);
        checks_spec.kind = SandboxKind::Checks;
        checks_spec.home = home.clone();
        checks_spec.workdir = work;
        checks_spec.data_dir = data;
        checks_spec.tmp_dirs = vec![tmp];
        checks_spec.state_dirs = Vec::new();
        checks_spec.deny_read =
            resolve_deny_read(SandboxKind::Checks, &home, None, &[], &cfg_deny, &[]);
        let checks_profile = root.join("checks-deny.sb");
        std::fs::write(&checks_profile, generate_profile(&checks_spec).unwrap()).unwrap();
        let mut checks_script = format!("set -e\ncat '{}' >/dev/null\n", neighbor.display());
        for rel in default_files.iter().chain(cred_files.iter()) {
            checks_script.push_str(&format!(
                "if cat '{}' >/dev/null 2>&1; then echo 'CHECK LEU {}' >&2; exit 42; fi\n",
                home.join(rel).display(),
                rel
            ));
        }
        let status = run_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                checks_profile.to_str().unwrap(),
                "/bin/sh",
                "-c",
                &checks_script,
            ]),
            std::time::Duration::from_secs(10),
        );
        assert!(
            status.success(),
            "checks sandbox-exec terminou com {status}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_allows_only_designated_temp_paths_and_denies_reads() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        let home = root.join("home");
        let work = root.join("work");
        let other_repo = root.join("other-repo");
        let state = home.join(".claude");
        let data = root.join("data");
        let denied_read = home.join(".ssh");
        for path in [
            &home,
            &work,
            &other_repo,
            &state,
            &data,
            &denied_read,
            &root.join("tmp"),
        ] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(home.join("outside.txt"), "private").unwrap();
        std::fs::write(state.join("state.txt"), "state").unwrap();
        std::fs::write(home.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(denied_read.join("key"), "secret").unwrap();
        let mut input = spec(root);
        input.workdir = work.clone();
        input.home = home.clone();
        input.state_dirs = vec![SandboxPath::Subpath(state.clone())];
        input.data_dir = data.clone();
        input.tmp_dirs = vec![root.join("tmp")];
        input.deny_read = vec![denied_read.clone()];
        let profile = generate_profile(&input).unwrap();
        let profile_path = root.join("profile.sb");
        std::fs::write(&profile_path, profile).unwrap();
        let script = format!(
            "set -e; echo ok > '{}'; echo ok > '{}'; echo ok > '{}'; \
             for p in '{}' '{}' '{}' '{}'; do if echo no > \"$p\" 2>/dev/null; then exit 41; fi; done; \
             if cat '{}' >/dev/null 2>&1; then exit 42; fi",
            work.join("allowed").display(),
            state.join("allowed").display(),
            root.join("tmp/allowed").display(),
            home.join(".claude/settings.json").display(),
            home.join("outside.txt").display(),
            other_repo.join("escape").display(),
            data.join("escape").display(),
            denied_read.join("key").display()
        );
        let status = run_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                profile_path.to_str().unwrap(),
                "/bin/sh",
                "-c",
                &script,
            ]),
            std::time::Duration::from_secs(10),
        );
        assert!(status.success(), "sandbox-exec terminou com {status}");
    }

    #[test]
    fn claude_json_regex_is_anchored_and_escapes_home_path() {
        use crate::{Adapter, ClaudeAdapter};

        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home[one]");
        std::fs::create_dir_all(&home).unwrap();
        let canonical_home = home.canonicalize().unwrap();
        let pattern = claude_json_state_regex(&home).unwrap();
        assert_eq!(
            pattern,
            format!(
                "^{}/\\.claude\\.json(\\.[^/]*)?$",
                regex_escape(&canonical_home.to_string_lossy())
            )
        );
        assert!(pattern.starts_with('^') && pattern.ends_with('$'));

        let mut input = spec(temp.path());
        input.home = home.clone();
        input.state_dirs = ClaudeAdapter::new().sandbox_state_dirs(&home);
        let profile = generate_profile(&input).unwrap();
        assert!(profile.contains(&format!("(allow file-write* (regex #\"{pattern}\"))")));
        assert!(
            !profile.contains("\\\\."),
            "barra invertida duplicada no literal bruto"
        );
    }

    #[test]
    fn protected_path_matcher_covers_children_parents_case_and_traversal() {
        for yes in [
            "octryx",
            "octryx/projeto.toml",
            "OCTRYX/PROJETO.TOML",
            "src/../octryx/projeto.toml",
            "octryx.toml",
            "./octryx.toml",
            "OCTRYX.toml",
            ".claude/settings.json",
            ".claude/hooks/pre.sh",
            "src/../.mcp.json",
            ".codex/config.toml",
            ".kiro/agents/x.json",
            ".claude",
            ".agents/hooks.json",
        ] {
            assert!(is_protected_worktree_path(yes), "{yes}");
        }
        for no in [
            "src/lib.rs",
            ".claude/notes.md",
            ".kiro/steering/a.md",
            ".agents/plugins/x",
            "octryx.toml.bak",
            "",
            "../octryx.toml",
            ".",
        ] {
            assert!(!is_protected_worktree_path(no), "{no}");
        }
    }

    #[test]
    fn profile_denies_every_protected_path_after_the_allows_for_non_lead_kinds() {
        let temp = TempDir::new().unwrap();
        let data_dir = temp.path().join("data");
        let tmp_work = TempDir::new_in("/tmp").unwrap();
        let layouts = [
            (data_dir.join("worktrees/a"), data_dir.clone()),
            (tmp_work.path().to_path_buf(), data_dir.clone()),
        ];
        for (workdir, data) in layouts {
            std::fs::create_dir_all(&workdir).unwrap();
            for kind in [
                SandboxKind::Worker,
                SandboxKind::Reviewer,
                SandboxKind::Checks,
            ] {
                let mut input = spec(temp.path());
                input.kind = kind;
                input.workdir = workdir.clone();
                input.data_dir = data.clone();
                let profile = generate_profile(&input).unwrap();
                let root = canonical_or_nearest(&workdir).unwrap();
                let last_allow = profile.rfind("(allow file-write*").unwrap();
                for rel in PROTECTED_WORKTREE_PATHS {
                    // Os arquivos ainda não existem: a regra vale pelo caminho.
                    let rule = format!(
                        "(deny file-write* (subpath \"{}\"))",
                        root.join(rel).display()
                    );
                    let at = profile
                        .find(&rule)
                        .unwrap_or_else(|| panic!("{kind:?} sem negação de {rel}"));
                    assert!(at > last_allow, "{kind:?}: {rel} antes das liberações");
                }
                for dir in [".claude", ".kiro", ".gemini", ".agents"] {
                    let rule = format!(
                        "(deny file-write-unlink (literal \"{}\"))",
                        root.join(dir).display()
                    );
                    assert!(profile.find(&rule).unwrap() > last_allow, "{dir}");
                }
                let workdir_rule =
                    format!("(deny file-write-unlink (literal \"{}\"))", root.display());
                assert!(profile.find(&workdir_rule).unwrap() > last_allow);
            }
        }
    }

    #[test]
    fn lead_profile_does_not_deny_protected_worktree_paths() {
        let temp = TempDir::new().unwrap();
        let mut input = spec(temp.path());
        input.kind = SandboxKind::Lead;
        std::fs::create_dir_all(&input.workdir).unwrap();
        let profile = generate_profile(&input).unwrap();
        assert!(!profile.contains("octryx-playbook.md"));
        assert!(!profile.contains("file-write-unlink"));
    }

    #[test]
    fn profile_keeps_ordinary_siblings_writable() {
        // Só os caminhos protegidos e seus pais (contra renomear) têm negação; nada nega a pasta
        // `.claude` como subpath, o que impediria `.claude/notes.md`.
        let temp = TempDir::new().unwrap();
        let input = spec(temp.path());
        std::fs::create_dir_all(&input.workdir).unwrap();
        let profile = generate_profile(&input).unwrap();
        let root = canonical_or_nearest(&input.workdir).unwrap();
        for dir in [".claude", ".kiro", ".gemini", ".agents"] {
            let subpath = format!(
                "(deny file-write* (subpath \"{}\"))",
                root.join(dir).display()
            );
            assert!(!profile.contains(&subpath), "{dir}");
        }
    }

    /// Roda `script` no worktree sob o perfil gerado e devolve o status.
    #[cfg(target_os = "macos")]
    fn run_worker_script(
        kind: SandboxKind,
        root: &Path,
        workdir: &Path,
        data_dir: &Path,
        script: &str,
    ) -> std::process::ExitStatus {
        let home = root.join("home");
        let tmp = root.join("tmp");
        for path in [workdir, data_dir, &home, &tmp] {
            std::fs::create_dir_all(path).unwrap();
        }
        let mut input = spec(root);
        input.kind = kind;
        input.workdir = workdir.to_path_buf();
        input.data_dir = data_dir.to_path_buf();
        input.home = home;
        input.tmp_dirs = vec![tmp];
        let profile_path = root.join("protected.sb");
        std::fs::write(&profile_path, generate_profile(&input).unwrap()).unwrap();
        run_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args([
                    "-f",
                    profile_path.to_str().unwrap(),
                    "/bin/sh",
                    "-c",
                    script,
                ])
                .current_dir(workdir),
            std::time::Duration::from_secs(10),
        )
    }

    #[cfg(target_os = "macos")]
    fn protected_worktree_case(root: &Path, workdir: &Path, data_dir: &Path) {
        std::fs::create_dir_all(workdir.join(".claude/hooks")).unwrap();
        std::fs::write(workdir.join("octryx.toml"), "original").unwrap();
        std::fs::write(workdir.join(".claude/settings.json"), "original").unwrap();
        for kind in [SandboxKind::Worker, SandboxKind::Checks] {
            // Cada tentativa precisa falhar (códigos 1x); o que é comum precisa passar.
            let script = "\
                if echo x > octryx.toml 2>/dev/null; then exit 11; fi; \
                if echo x > .claude/settings.json 2>/dev/null; then exit 12; fi; \
                if echo x > .mcp.json 2>/dev/null; then exit 13; fi; \
                if echo x > .claude/hooks/new.sh 2>/dev/null; then exit 14; fi; \
                if mkdir .codex 2>/dev/null; then exit 15; fi; \
                if mv .claude .claude-x 2>/dev/null; then exit 16; fi; \
                if rm -f octryx.toml 2>/dev/null; then exit 17; fi; \
                if rm -rf .claude 2>/dev/null; then exit 18; fi; \
                if mv octryx.toml octryx.toml.old 2>/dev/null; then exit 19; fi; \
                echo ok > notes.txt; \
                echo ok > .claude/notes.md; \
                mkdir -p .kiro && echo ok > .kiro/steering.md";
            let status = run_worker_script(kind, root, workdir, data_dir, script);
            assert!(
                status.success(),
                "{kind:?}: sandbox-exec terminou com {status}"
            );
            assert_eq!(
                std::fs::read_to_string(workdir.join("octryx.toml")).unwrap(),
                "original"
            );
            assert!(workdir.join(".claude/settings.json").is_file());
            assert!(!workdir.join(".mcp.json").exists());
            let _ = std::fs::remove_dir_all(workdir.join(".kiro"));
            let _ = std::fs::remove_file(workdir.join(".claude/notes.md"));
        }
        // O mesmo worktree sem sandbox continua gravável: o daemon grava fora.
        std::fs::write(workdir.join("octryx.toml"), "daemon").unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_denies_protected_worktree_config_but_not_siblings() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-protected-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        protected_worktree_case(root, &root.join("work"), &root.join("data"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_denies_protected_worktree_config_inside_data_dir() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-protected-datadir-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        let data_dir = root.join("data");
        protected_worktree_case(root, &data_dir.join("worktrees/a"), &data_dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_denies_protected_worktree_config_in_private_tmp() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-protected-tmp-")
            .tempdir_in("/private/tmp")
            .unwrap();
        let root = temp.path();
        protected_worktree_case(root, &root.join("work"), &root.join("data"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_denies_creating_protected_file_that_does_not_exist_yet() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-protected-new-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        let workdir = root.join("work");
        std::fs::create_dir_all(&workdir).unwrap();
        let script = "\
            if echo x > octryx-playbook.md 2>/dev/null; then exit 21; fi; \
            if echo x > .agents/hooks.json 2>/dev/null; then exit 22; fi; \
            if mkdir -p .claude/agents 2>/dev/null; then exit 23; fi; \
            if echo x > .gemini/settings.json 2>/dev/null; then exit 24; fi; \
            mkdir -p .agents .gemini && echo ok > .agents/other.json && echo ok > .gemini/other.json";
        let status = run_worker_script(
            SandboxKind::Worker,
            root,
            &workdir,
            &root.join("data"),
            script,
        );
        assert!(status.success(), "sandbox-exec terminou com {status}");
        assert!(workdir.join(".agents/other.json").is_file());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_denies_renaming_parent_dir_and_moving_the_worktree() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-protected-rename-")
            .tempdir_in("/private/tmp")
            .unwrap();
        let root = temp.path();
        let workdir = root.join("work");
        std::fs::create_dir_all(workdir.join(".claude")).unwrap();
        std::fs::write(workdir.join(".claude/settings.json"), "original").unwrap();
        let script = format!(
            "if mv .claude x 2>/dev/null; then exit 31; fi; \
             if mv '{work}' '{work}-x' 2>/dev/null; then exit 32; fi; \
             if rmdir .claude 2>/dev/null; then exit 33; fi; \
             exit 0",
            work = workdir.display()
        );
        let status = run_worker_script(
            SandboxKind::Worker,
            root,
            &workdir,
            &root.join("data"),
            &script,
        );
        assert!(status.success(), "sandbox-exec terminou com {status}");
        assert_eq!(
            std::fs::read_to_string(workdir.join(".claude/settings.json")).unwrap(),
            "original"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_reallows_only_worker_worktree_inside_data_dir() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-datadir-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        let data_dir = root.join("data");
        let workdir = data_dir.join("worktrees/a");
        let other_worktree = data_dir.join("worktrees/b");
        let home = root.join("home");
        let tmp = root.join("tmp");
        for path in [&workdir, &other_worktree, &home, &tmp] {
            std::fs::create_dir_all(path).unwrap();
        }
        std::fs::write(data_dir.join("octryx.db"), "state").unwrap();
        let mut input = spec(root);
        input.data_dir = data_dir.clone();
        input.workdir = workdir.clone();
        input.home = home;
        input.tmp_dirs = vec![tmp];
        let profile_path = root.join("data-dir.sb");
        std::fs::write(&profile_path, generate_profile(&input).unwrap()).unwrap();
        let script = format!(
            "set -e; echo allowed > '{}'; if echo denied > '{}' 2>/dev/null; then exit 61; fi; if echo denied > '{}' 2>/dev/null; then exit 62; fi",
            workdir.join("allowed").display(),
            other_worktree.join("escape").display(),
            data_dir.join("octryx.db").display()
        );
        let status = run_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                profile_path.to_str().unwrap(),
                "/bin/sh",
                "-c",
                &script,
            ]),
            std::time::Duration::from_secs(10),
        );
        assert!(status.success(), "sandbox-exec terminou com {status}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_allows_claude_atomic_json_rewrite_but_denies_other_home_files() {
        use crate::{Adapter, ClaudeAdapter};

        let temp = tempfile::Builder::new()
            .prefix("octryx-claude-json-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path();
        let home = root.join("home");
        let workdir = root.join("work");
        let tmp = root.join("tmp");
        let data_dir = root.join("data");
        for path in [&home, &workdir, &tmp, &data_dir] {
            std::fs::create_dir_all(path).unwrap();
        }
        let mut input = spec(root);
        input.home = home.clone();
        input.workdir = workdir;
        input.tmp_dirs = vec![tmp];
        input.data_dir = data_dir;
        input.state_dirs = ClaudeAdapter::new().sandbox_state_dirs(&home);
        let profile_path = root.join("claude-json.sb");
        std::fs::write(&profile_path, generate_profile(&input).unwrap()).unwrap();
        let script = format!(
            "set -e; printf state > '{}'; mv '{}' '{}'; if printf denied > '{}' 2>/dev/null; then exit 71; fi",
            home.join(".claude.json.tmp.123").display(),
            home.join(".claude.json.tmp.123").display(),
            home.join(".claude.json").display(),
            home.join(".outro").display()
        );
        let status = run_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                profile_path.to_str().unwrap(),
                "/bin/sh",
                "-c",
                &script,
            ]),
            std::time::Duration::from_secs(10),
        );
        assert!(status.success(), "sandbox-exec terminou com {status}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_git_allows_own_branch_denies_other_refs_and_avoids_packed_refs_lock_noise() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-git-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        real_git_case(temp.path());
    }

    /// O mesmo cenário com o repositório sob `/private/tmp`, que é raiz gravável genérica do
    /// perfil: o gitdir comum precisa continuar fechado fora do conjunto da própria branch.
    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_git_keeps_refs_closed_when_the_repository_lives_in_tmp() {
        let temp = tempfile::Builder::new()
            .prefix("octryx-git-tmp-")
            .tempdir_in("/private/tmp")
            .unwrap();
        real_git_case(temp.path());
    }

    #[cfg(target_os = "macos")]
    fn real_git_case(root: &Path) {
        use std::process::Command;
        let root = &root.canonicalize().unwrap();
        let repo = root.join("repo");
        let wt = root.join("worktree");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            output_with_timeout(
                Command::new("/usr/bin/git").current_dir(cwd).args(args),
                std::time::Duration::from_secs(10),
            )
        };
        assert!(git(&repo, &["init", "-q", "-b", "main"]).status.success());
        assert!(
            git(
                &repo,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "init"
                ]
            )
            .status
            .success()
        );
        assert!(
            git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-qb",
                    "octryx/example",
                    wt.to_str().unwrap()
                ]
            )
            .status
            .success()
        );
        assert!(git(&wt, &["pack-refs", "--all"]).status.success());
        let main_before = String::from_utf8(git(&repo, &["rev-parse", "refs/heads/main"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        assert!(repo.join(".git/packed-refs").is_file());
        let common = PathBuf::from(
            String::from_utf8(git(&wt, &["rev-parse", "--git-common-dir"]).stdout)
                .unwrap()
                .trim(),
        );
        let common = if common.is_absolute() {
            common
        } else {
            wt.join(common)
        }
        .canonicalize()
        .unwrap();
        let branch = "octryx/example";
        let sha = String::from_utf8(git(&wt, &["rev-parse", "HEAD"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mut input = spec(root);
        input.workdir = wt.clone();
        input.home = home;
        input.git = Some(GitWriteSet {
            common_dir: common.clone(),
            worktree_name: "worktree".into(),
            branch: branch.into(),
            unmanaged: false,
            refs_parent_to_create: None,
        });
        let profile_path = root.join("git.sb");
        std::fs::write(&profile_path, generate_profile(&input).unwrap()).unwrap();
        let commit_stderr = wt.join("git-commit.stderr");
        let script = format!(
            "set -e; echo change > file; git add file; git -c user.name=Test -c user.email=test@example commit -qm update 2> '{stderr}'; \
             if git update-ref refs/heads/main {sha}; then exit 51; fi; \
             if git branch other; then exit 52; fi; \
             if git config octryx.bad value; then exit 53; fi; \
             if printf 'refs/heads/main %s\\n' {sha} > '{packed_lock}' && mv '{packed_lock}' '{packed_refs}'; then exit 54; fi; \
             rm -f '{packed_lock}'",
            stderr = commit_stderr.display(),
            packed_lock = common.join("packed-refs.lock").display(),
            packed_refs = common.join("packed-refs").display(),
        );
        let output = output_with_timeout(
            Command::new("/usr/bin/sandbox-exec")
                .args([
                    "-f",
                    profile_path.to_str().unwrap(),
                    "/bin/sh",
                    "-c",
                    &script,
                ])
                .current_dir(&wt)
                .env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_0", "gc.auto")
                .env("GIT_CONFIG_VALUE_0", "0")
                .env("GIT_CONFIG_KEY_1", "maintenance.auto")
                .env("GIT_CONFIG_VALUE_1", "false"),
            std::time::Duration::from_secs(15),
        );
        assert!(
            output.status.success(),
            "git sandbox test terminou com {}; stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = std::fs::read_to_string(commit_stderr).unwrap();
        assert!(
            !stderr.contains("packed-refs.lock"),
            "git commit emitiu ruído sobre packed-refs.lock: {stderr}"
        );
        let main_after = String::from_utf8(git(&repo, &["rev-parse", "refs/heads/main"]).stdout)
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(main_after, main_before, "a tentativa de rename moveu main");
    }

    #[test]
    fn seatbelt_profile_denies_network_only_for_checks() {
        let temp = TempDir::new().unwrap();
        let mut checks = spec(temp.path());
        checks.kind = SandboxKind::Checks;
        checks.deny_network = true;
        let denied = generate_profile(&checks).unwrap();
        assert!(denied.contains("(deny network*)"), "{denied}");

        checks.deny_network = false;
        let allowed = generate_profile(&checks).unwrap();
        assert!(!allowed.contains("(deny network*)"), "{allowed}");

        for kind in [SandboxKind::Worker, SandboxKind::Reviewer] {
            let mut other = spec(temp.path());
            other.kind = kind;
            other.deny_network = true;
            let profile = generate_profile(&other).unwrap();
            assert!(
                !profile.contains("(deny network*)"),
                "{kind:?} nunca deve receber (deny network*): {profile}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_checks_network_allows_and_denies_loopback_tcp() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let work = root.join("work");
        let data = root.join("data");
        let home = root.join("home");
        let tmp = root.join("tmp");
        for path in [&work, &data, &home, &tmp] {
            std::fs::create_dir_all(path).unwrap();
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = std::sync::Arc::clone(&stop);
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !stop_thread.load(std::sync::atomic::Ordering::Acquire)
                && std::time::Instant::now() < deadline
            {
                if let Ok((stream, _)) = listener.accept() {
                    drop(stream);
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
        });

        let probe = "import socket, sys; s = socket.create_connection(('127.0.0.1', int(sys.argv[1])), timeout=2); s.close()";

        let mut allow_spec = spec(root);
        allow_spec.kind = SandboxKind::Checks;
        allow_spec.workdir = work.clone();
        allow_spec.data_dir = data.clone();
        allow_spec.home = home.clone();
        allow_spec.tmp_dirs = vec![tmp.clone()];
        allow_spec.deny_network = false;
        let allow_profile = root.join("checks-net-allow.sb");
        std::fs::write(&allow_profile, generate_profile(&allow_spec).unwrap()).unwrap();
        let allow_out = output_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                allow_profile.to_str().unwrap(),
                "python3",
                "-c",
                probe,
                &port.to_string(),
            ]),
            std::time::Duration::from_secs(10),
        );
        assert!(
            allow_out.status.success(),
            "checks com network allow falhou ({}): {}",
            allow_out.status,
            String::from_utf8_lossy(&allow_out.stderr)
        );

        let mut deny_spec = allow_spec;
        deny_spec.deny_network = true;
        let deny_profile = root.join("checks-net-deny.sb");
        std::fs::write(&deny_profile, generate_profile(&deny_spec).unwrap()).unwrap();
        let deny_out = output_with_timeout(
            std::process::Command::new("/usr/bin/sandbox-exec").args([
                "-f",
                deny_profile.to_str().unwrap(),
                "python3",
                "-c",
                probe,
                &port.to_string(),
            ]),
            std::time::Duration::from_secs(10),
        );
        stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = accept_thread.join();
        assert!(
            !deny_out.status.success(),
            "checks com network deny conseguiu conectar em 127.0.0.1:{port}"
        );
    }

    #[test]
    fn lead_profile_allows_repo_git_caches_and_lead_writable_and_skips_deny_read() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let home = root.join("home");
        let repo = root.join("repo");
        let wt = root.join("wt");
        let common = repo.join(".git");
        let private = common.join("worktrees/wt");
        let extra = root.join("extra-dir");
        let data = root.join("data");
        for p in [&home, &wt, &private, &extra, &data] {
            std::fs::create_dir_all(p).unwrap();
        }
        let mut input = spec(root);
        input.kind = SandboxKind::Lead;
        input.workdir = wt.join("sub");
        input.home = home.clone();
        input.data_dir = data.clone();
        input.extra_writable = vec![extra.clone()];
        input.deny_read = vec![home.join(".ssh")];
        input.deny_network = true;
        input.lead_git = Some(LeadGitDirs {
            repo_root: wt.clone(),
            common_dir: common.clone(),
            private_dir: Some(private.clone()),
        });
        let profile = generate_profile(&input).unwrap();
        assert!(!profile.contains("(deny file-read*"), "{profile}");
        assert!(!profile.contains("(deny network*)"), "{profile}");
        for allowed in [
            wt.clone(),
            common.clone(),
            private.clone(),
            extra.clone(),
            home.join(".gradle/caches"),
            home.join(".gradle/wrapper"),
            home.join(".gradle/daemon"),
            home.join(".gradle/native"),
            home.join(".m2/repository"),
            home.join("go/pkg/mod"),
            home.join(".bun/install/cache"),
            home.join(".yarn/berry/cache"),
            home.join("Library/pnpm/store"),
            home.join(".local/share/pnpm/store"),
        ] {
            let line = format!(
                "(allow file-write* (subpath \"{}\"))",
                canonical_or_nearest(&allowed).unwrap().display()
            );
            assert!(profile.contains(&line), "faltou {line}\n{profile}");
        }
        let data_deny = format!(
            "(deny file-write* (subpath \"{}\"))",
            canonical_or_nearest(&data).unwrap().display()
        );
        let common_hooks_deny = format!(
            "(deny file-write* (subpath \"{}\"))",
            canonical_or_nearest(&common.join("hooks"))
                .unwrap()
                .display()
        );
        let private_hooks_deny = format!(
            "(deny file-write* (subpath \"{}\"))",
            canonical_or_nearest(&private.join("hooks"))
                .unwrap()
                .display()
        );
        let common_allow = format!(
            "(allow file-write* (subpath \"{}\"))",
            canonical_or_nearest(&common).unwrap().display()
        );
        assert!(profile.contains(&data_deny));
        assert!(profile.find(&common_allow).unwrap() < profile.find(&common_hooks_deny).unwrap());
        assert!(profile.contains(&private_hooks_deny));
        // Não reabre nada dentro de data_dir para Lead.
        assert!(!profile[profile.find(&data_deny).unwrap()..].contains(&common_allow));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_lead_git_ops_reads_ssh_lead_writable_and_denies_escapes() {
        use std::process::Command;
        let temp = tempfile::Builder::new()
            .prefix("octryx-lead-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let neighbor = root.join("neighbor");
        let data = root.join("data");
        let worker_wt = data.join("worktrees/w1");
        let extra = root.join("extra");
        let tmp = root.join("tmp");
        for p in [
            &home,
            &home.join(".ssh"),
            &home.join(".claude"),
            &repo,
            &neighbor,
            &worker_wt,
            &extra,
            &tmp,
        ] {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(home.join(".ssh/id_example"), "fake-key").unwrap();
        std::fs::write(home.join(".claude/settings.json"), "{}").unwrap();
        std::fs::write(data.join("octryx.db"), "db").unwrap();

        let git = |cwd: &Path, args: &[&str]| {
            output_with_timeout(
                Command::new("/usr/bin/git").current_dir(cwd).args(args),
                std::time::Duration::from_secs(10),
            )
        };
        assert!(git(&repo, &["init", "-q", "-b", "main"]).status.success());
        assert!(
            git(
                &repo,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "init"
                ]
            )
            .status
            .success()
        );
        let common = repo.join(".git").canonicalize().unwrap();
        let input = SandboxSpec {
            kind: SandboxKind::Lead,
            workdir: repo.clone(),
            git: None,
            lead_git: Some(LeadGitDirs {
                repo_root: repo.clone(),
                common_dir: common.clone(),
                private_dir: None,
            }),
            home: home.clone(),
            tmp_dirs: vec![tmp],
            state_dirs: vec![SandboxPath::Subpath(home.join(".claude"))],
            extra_writable: vec![extra.clone()],
            deny_read: default_deny_read(&home),
            deny_network: false,
            strict: false,
            proxy_port: None,
            cache_dir: None,
            project_scope: None,
            strict_read: Vec::new(),
            data_dir: data.clone(),
        };
        let profile_path = root.join("lead.sb");
        std::fs::write(&profile_path, generate_profile(&input).unwrap()).unwrap();
        let script = format!(
            "set -e; \
             echo ok > lead.txt; \
             git add lead.txt; \
             git -c user.name=Test -c user.email=test@example commit -qm lead-commit; \
             git checkout -qb feat; \
             echo feat > feat.txt; \
             git add feat.txt; \
             git -c user.name=Test -c user.email=test@example commit -qm feat-commit; \
             git checkout -q main; \
             git merge --no-ff -q -m merge-feat feat; \
             echo ok > '{extra}/allowed'; \
             cat '{ssh}' >/dev/null; \
             for d in '{home_esc}' '{neighbor_esc}' '{hook_esc}' '{db_esc}' '{wt_esc}' '{settings}'; do \
               if echo no > \"$d\" 2>/dev/null; then echo \"ESCAPOU $d\" >&2; exit 81; fi; \
             done",
            extra = extra.display(),
            ssh = home.join(".ssh/id_example").display(),
            home_esc = home.join("escape").display(),
            neighbor_esc = neighbor.join("escape").display(),
            hook_esc = common.join("hooks/post-commit").display(),
            db_esc = data.join("octryx.db").display(),
            wt_esc = worker_wt.join("escape").display(),
            settings = home.join(".claude/settings.json").display(),
        );
        let out = output_with_timeout(
            Command::new("/usr/bin/sandbox-exec")
                .args([
                    "-f",
                    profile_path.to_str().unwrap(),
                    "/bin/sh",
                    "-c",
                    &script,
                ])
                .current_dir(&repo),
            std::time::Duration::from_secs(15),
        );
        assert!(
            out.status.success(),
            "lead sandbox-exec falhou ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_lead_linked_worktree_and_subfolder() {
        use std::process::Command;
        let temp = tempfile::Builder::new()
            .prefix("octryx-lead-wt-seatbelt-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("home");
        let main_repo = root.join("main-repo");
        let wt = root.join("linked-wt");
        let sub = wt.join("packages/app");
        let data = root.join("data");
        let tmp = root.join("tmp");
        for p in [&home, &main_repo, &data, &tmp] {
            std::fs::create_dir_all(p).unwrap();
        }
        let git = |cwd: &Path, args: &[&str]| {
            output_with_timeout(
                Command::new("/usr/bin/git").current_dir(cwd).args(args),
                std::time::Duration::from_secs(10),
            )
        };
        assert!(
            git(&main_repo, &["init", "-q", "-b", "main"])
                .status
                .success()
        );
        assert!(
            git(
                &main_repo,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example",
                    "commit",
                    "--allow-empty",
                    "-qm",
                    "init"
                ]
            )
            .status
            .success()
        );
        assert!(
            git(
                &main_repo,
                &["worktree", "add", "-qb", "lead/wt", wt.to_str().unwrap()]
            )
            .status
            .success()
        );
        std::fs::create_dir_all(&sub).unwrap();
        let common = main_repo.join(".git").canonicalize().unwrap();
        let private = common.join("worktrees/linked-wt").canonicalize().unwrap();
        let input = SandboxSpec {
            kind: SandboxKind::Lead,
            workdir: sub.clone(),
            git: None,
            lead_git: Some(LeadGitDirs {
                repo_root: wt.clone(),
                common_dir: common.clone(),
                private_dir: Some(private.clone()),
            }),
            home: home.clone(),
            tmp_dirs: vec![tmp],
            state_dirs: vec![],
            extra_writable: vec![],
            deny_read: vec![],
            deny_network: false,
            strict: false,
            proxy_port: None,
            cache_dir: None,
            project_scope: None,
            strict_read: Vec::new(),
            data_dir: data,
        };
        let profile_path = root.join("lead-wt.sb");
        std::fs::write(&profile_path, generate_profile(&input).unwrap()).unwrap();
        let script = format!(
            "set -e; \
             echo ok > '{wt_root_file}'; \
             git add -A; \
             git -c user.name=Test -c user.email=test@example commit -qm wt-commit; \
             git checkout -qb wt-feat; \
             echo x > '{sub_file}'; \
             git add -A; \
             git -c user.name=Test -c user.email=test@example commit -qm wt-feat; \
             git checkout -q lead/wt; \
             git merge --no-ff -q -m merge-wt wt-feat; \
             for d in '{common_hook}' '{private_hook}' '{home_esc}'; do \
               if echo no > \"$d\" 2>/dev/null; then echo \"ESCAPOU $d\" >&2; exit 82; fi; \
             done",
            wt_root_file = wt.join("root-ok.txt").display(),
            sub_file = sub.join("sub-ok.txt").display(),
            common_hook = common.join("hooks/pre-commit").display(),
            private_hook = private.join("hooks/pre-commit").display(),
            home_esc = home.join("escape").display(),
        );
        let out = output_with_timeout(
            Command::new("/usr/bin/sandbox-exec")
                .args([
                    "-f",
                    profile_path.to_str().unwrap(),
                    "/bin/sh",
                    "-c",
                    &script,
                ])
                .current_dir(&sub),
            std::time::Duration::from_secs(15),
        );
        assert!(
            out.status.success(),
            "lead linked worktree sandbox-exec falhou ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[cfg(target_os = "macos")]
    fn run_with_timeout(
        command: &mut std::process::Command,
        timeout: std::time::Duration,
    ) -> std::process::ExitStatus {
        output_with_timeout(command, timeout).status
    }

    /// Exercita o serviço real do macOS. Apenas o chaveiro descartável é
    /// passado ao security, inclusive no caminho de limpeza após erro.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requer sessão macOS com serviço de Chaves e chaveiro temporário"]
    fn claude_lead_keychain_read_and_refresh_are_distinct() {
        use crate::Adapter;
        use std::{process::Command, time::Duration};
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = Command::new("/usr/bin/security")
                    .arg("delete-keychain")
                    .arg(&self.0)
                    .output();
            }
        }
        // O perfil libera /tmp e /var/folders. Colocar o HOME fictício fora
        // delas para que o teste não aprove gravações por uma regra de TMPDIR.
        let temp = tempfile::Builder::new()
            .prefix("octryx-keychain-")
            .tempdir_in(std::env::current_dir().unwrap())
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut input = spec(&root);
        input.kind = SandboxKind::Lead;
        let folder = input.home.join("Library/Keychains");
        for dir in [
            &folder,
            &input.workdir,
            &input.data_dir,
            &root.join("tmp"),
            &input.home.join(".claude"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        input.state_dirs = crate::ClaudeAdapter::new().sandbox_state_dirs(&input.home);
        let profile = generate_profile(&input).unwrap();
        let keychain = folder.join("fixture.keychain-db");
        let invoke = |sandbox: bool, args: &[&str]| {
            let mut cmd = if sandbox {
                let mut cmd = Command::new("/usr/bin/sandbox-exec");
                cmd.args(["-p", &profile, "/usr/bin/security"]);
                cmd
            } else {
                Command::new("/usr/bin/security")
            };
            cmd.current_dir(&input.workdir)
                .env_clear()
                .env("HOME", &input.home)
                .env("USER", std::env::var_os("USER").unwrap())
                .env("PATH", "/usr/bin:/bin")
                .env("TMPDIR", root.join("tmp"))
                .args(args)
                .arg(&keychain);
            output_with_timeout(&mut cmd, Duration::from_secs(8))
        };
        let cleanup = Cleanup(keychain.clone());
        assert!(
            invoke(false, &["create-keychain", "-p", "local-test"])
                .status
                .success()
        );
        let write = |sandbox, value: &str| {
            invoke(
                sandbox,
                &[
                    "add-generic-password",
                    "-U",
                    "-a",
                    "synthetic",
                    "-s",
                    "octryx-test",
                    "-w",
                    value,
                ],
            )
        };
        let read = || {
            invoke(
                true,
                &[
                    "find-generic-password",
                    "-a",
                    "synthetic",
                    "-s",
                    "octryx-test",
                    "-w",
                ],
            )
        };
        assert!(write(false, "first").status.success());
        assert_eq!(read().stdout, b"first\n");
        let denied = write(true, "second");
        assert!(!denied.status.success());
        assert!(String::from_utf8_lossy(&denied.stderr).contains("Operation not permitted"));
        assert_eq!(read().stdout, b"first\n");
        assert!(write(false, "third").status.success());
        assert_eq!(read().stdout, b"third\n");
        drop(cleanup);
        assert!(!keychain.exists());
    }

    #[cfg(target_os = "macos")]
    fn output_with_timeout(
        command: &mut std::process::Command,
        timeout: std::time::Duration,
    ) -> std::process::Output {
        use std::process::Stdio;
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        loop {
            if child.try_wait().unwrap().is_some() {
                return child.wait_with_output().unwrap();
            }
            if start.elapsed() > timeout {
                let _ = child.kill();
                let _ = child.wait();
                panic!("processo excedeu timeout de {timeout:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}

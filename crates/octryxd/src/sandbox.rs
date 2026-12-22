//! Sandbox de sistema dos workers (EXEC-013, R3).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use octryx_adapters::{
    Adapter, GitWriteSet, SandboxKind, SandboxSpec, expand_home_path, generate_landlock_rules,
    generate_profile, resolve_deny_read,
};
use octryx_core::WorkerSandboxMode;
use octryx_core::api::{SessionSandbox, SessionSandboxKind};
use tracing::warn;

pub(crate) const DEFAULT_SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SandboxPlatform {
    Macos,
    Linux { abi2: bool },
    Other,
}

#[derive(Debug)]
pub(crate) struct WorkerSandboxPlan {
    pub info: SessionSandbox,
    pub exec_path: Option<PathBuf>,
}

/// Resolve o modo de sandbox para um worker. `is_macos` e `exec_path` são parâmetros para teste.
pub(crate) fn resolve_worker_sandbox(
    mode: WorkerSandboxMode,
    platform: SandboxPlatform,
    exec_path: &Path,
) -> Result<WorkerSandboxPlan, String> {
    match mode {
        WorkerSandboxMode::None => {
            let reason = "desativado por policy.worker_sandbox=none".to_string();
            warn!(%reason, "worker sem sandbox de sistema");
            Ok(none_plan(reason))
        }
        WorkerSandboxMode::Auto
            if matches!(
                platform,
                SandboxPlatform::Other | SandboxPlatform::Linux { abi2: false }
            ) =>
        {
            let reason =
                "sandbox de sistema indisponível neste sistema (worker_sandbox=auto)".to_string();
            warn!(%reason, "worker sem sandbox de sistema");
            Ok(none_plan(reason))
        }
        WorkerSandboxMode::Os if matches!(platform, SandboxPlatform::Other) => {
            Err("worker_sandbox=os não é suportado nesta plataforma".to_string())
        }
        WorkerSandboxMode::Os if matches!(platform, SandboxPlatform::Linux { abi2: false }) => {
            Err("worker_sandbox=os exige Landlock ABI 2 ou superior".to_string())
        }
        WorkerSandboxMode::Auto | WorkerSandboxMode::Os
            if matches!(platform, SandboxPlatform::Linux { abi2: true })
                && !exec_path.is_file() =>
        {
            if mode == WorkerSandboxMode::Os {
                Err(format!(
                    "worker_sandbox=os exige octryx-sandbox ao lado do daemon: {}",
                    exec_path.display()
                ))
            } else {
                let reason = format!(
                    "octryx-sandbox ausente ao lado do daemon: {}; worker_sandbox=auto seguiu sem sandbox",
                    exec_path.display()
                );
                warn!(%reason, "worker sem sandbox de sistema");
                Ok(none_plan(reason))
            }
        }
        WorkerSandboxMode::Auto if platform == SandboxPlatform::Macos && !exec_path.is_file() => {
            let reason =
                format!("{DEFAULT_SANDBOX_EXEC} ausente; worker_sandbox=auto seguiu sem sandbox");
            warn!(%reason, "worker sem sandbox de sistema");
            Ok(none_plan(reason))
        }
        WorkerSandboxMode::Os if platform == SandboxPlatform::Macos && !exec_path.is_file() => {
            Err(format!(
                "worker_sandbox=os exige sandbox-exec executável em {}",
                exec_path.display()
            ))
        }
        WorkerSandboxMode::Auto | WorkerSandboxMode::Os => Ok(WorkerSandboxPlan {
            info: SessionSandbox {
                kind: if matches!(platform, SandboxPlatform::Linux { .. }) {
                    SessionSandboxKind::LinuxLandlock
                } else {
                    SessionSandboxKind::MacosSeatbelt
                },
                reason: None,
            },
            exec_path: Some(exec_path.to_path_buf()),
        }),
    }
}

fn none_plan(reason: String) -> WorkerSandboxPlan {
    WorkerSandboxPlan {
        info: SessionSandbox {
            kind: SessionSandboxKind::None,
            reason: Some(reason),
        },
        exec_path: None,
    }
}

pub(crate) fn platform() -> SandboxPlatform {
    if cfg!(target_os = "macos") {
        SandboxPlatform::Macos
    } else if cfg!(target_os = "linux") {
        SandboxPlatform::Linux {
            abi2: crate::landlock::landlock_abi().is_some(),
        }
    } else {
        SandboxPlatform::Other
    }
}

pub(crate) fn default_launcher_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("octryx-sandbox")))
        .unwrap_or_else(|| PathBuf::from("octryx-sandbox"))
}

pub(crate) fn apply_sandbox_exec(
    exec_path: &Path,
    profile_path: &Path,
    program: &str,
    args: &[String],
) -> (String, Vec<String>) {
    let mut wrapped_args = vec!["-f".to_string(), profile_path.display().to_string()];
    wrapped_args.push(program.to_string());
    wrapped_args.extend(args.iter().cloned());
    (exec_path.display().to_string(), wrapped_args)
}

/// Resolve um nome simples de programa para caminho absoluto antes de embrulhá-lo em
/// `sandbox-exec`. Sem isso, quem resolve é o `execvp` do `sandbox-exec` com o `PATH` do filho,
/// que pode nem existir (`env_passthrough` sem `PATH`): o PTY só resolvia o programa de fora.
/// Usa o `PATH` do filho quando houver e, senão, o do daemon (mesma regra do PTY).
pub(crate) fn resolve_program_for_wrapper(program: &str, child_path: Option<&str>) -> String {
    if Path::new(program).components().count() > 1 {
        return program.to_string();
    }
    let search = child_path
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    if let Some(search) = search {
        for dir in std::env::split_paths(&search) {
            let candidate = dir.join(program);
            if candidate.is_file()
                && fs::metadata(&candidate)
                    .map(|meta| meta.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
            {
                return candidate.to_string_lossy().into_owned();
            }
        }
    }
    program.to_string()
}

pub(crate) fn write_profile(
    data_dir: &Path,
    session_id: &str,
    spec: &SandboxSpec,
) -> Result<PathBuf, String> {
    let profile_dir = data_dir.join("sandbox");
    fs::create_dir_all(&profile_dir).map_err(|err| {
        format!(
            "falha ao criar diretório de perfis '{}': {err}",
            profile_dir.display()
        )
    })?;
    fs::set_permissions(&profile_dir, Permissions::from_mode(0o700)).map_err(|err| {
        format!(
            "falha ao proteger diretório de perfis '{}': {err}",
            profile_dir.display()
        )
    })?;
    let profile_dir = profile_dir.canonicalize().map_err(|err| {
        format!(
            "falha ao canonicalizar diretório de perfis '{}': {err}",
            profile_dir.display()
        )
    })?;
    let profile_path = profile_dir.join(format!("{session_id}.sb"));
    let profile =
        generate_profile(spec).map_err(|err| format!("falha ao gerar perfil Seatbelt: {err}"))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&profile_path)
        .map_err(|err| format!("falha ao criar perfil '{}': {err}", profile_path.display()))?;
    if let Err(err) = file.write_all(profile.as_bytes()) {
        let _ = fs::remove_file(&profile_path);
        return Err(format!(
            "falha ao escrever perfil '{}': {err}",
            profile_path.display()
        ));
    }
    Ok(profile_path)
}

pub(crate) fn write_rules(
    data_dir: &Path,
    tag: &str,
    spec: &SandboxSpec,
) -> Result<PathBuf, String> {
    let dir = data_dir.join("sandbox");
    fs::create_dir_all(&dir).map_err(|e| format!("falha ao criar diretório de regras: {e}"))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o700))
        .map_err(|e| format!("falha ao proteger diretório de regras: {e}"))?;
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("falha ao canonicalizar diretório de regras: {e}"))?;
    let path = dir.join(format!("{tag}.json"));
    let bytes = serde_json::to_vec(
        &generate_landlock_rules(spec)
            .map_err(|e| format!("falha ao gerar regras Landlock: {e}"))?,
    )
    .map_err(|e| e.to_string())?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("falha ao criar regras '{}': {e}", path.display()))?;
    file.write_all(&bytes)
        .map_err(|e| format!("falha ao escrever regras: {e}"))?;
    Ok(path)
}

pub(crate) fn remove_profile(profile_path: Option<&Path>) {
    if let Some(path) = profile_path
        && let Err(err) = fs::remove_file(path)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        warn!(path = %path.display(), %err, "falha ao remover perfil Seatbelt");
    }
}

pub(crate) struct WorkerSandboxSpecInput<'a> {
    pub kind: SandboxKind,
    pub workdir: &'a Path,
    pub git: Option<GitWriteSet>,
    pub home: &'a Path,
    pub tmpdir: Option<&'a Path>,
    pub adapter: Option<&'a dyn Adapter>,
    pub extra_writable: &'a [String],
    pub deny_read: &'a [String],
    pub allow_read: &'a [String],
    pub deny_network: bool,
    pub data_dir: &'a Path,
}

pub(crate) fn sandbox_spec_for_worker(input: WorkerSandboxSpecInput<'_>) -> SandboxSpec {
    let state_dirs = input
        .adapter
        .map(|adapter| adapter.sandbox_state_dirs(input.home))
        .unwrap_or_default();
    // `sandbox_writable` libera escrita só ao worker; para o revisor conta apenas na leitura.
    let extra_writable = if input.kind == SandboxKind::Worker {
        input
            .extra_writable
            .iter()
            .map(|path| expand_home_path(path, input.home))
            .collect()
    } else {
        Vec::new()
    };
    let deny_read = resolve_deny_read(
        input.kind,
        input.home,
        input.adapter,
        input.extra_writable,
        input.deny_read,
        input.allow_read,
    );
    SandboxSpec {
        kind: input.kind,
        workdir: input.workdir.to_path_buf(),
        git: input.git,
        home: input.home.to_path_buf(),
        tmp_dirs: input.tmpdir.map(Path::to_path_buf).into_iter().collect(),
        state_dirs,
        extra_writable,
        deny_read,
        deny_network: input.kind == SandboxKind::Checks && input.deny_network,
        data_dir: input.data_dir.to_path_buf(),
    }
}

pub(crate) fn effective_home(env: &BTreeMap<String, String>, fallback: &Path) -> PathBuf {
    env.get("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        // Sem HOME, o PTY não tem diretório de usuário. Usar o workdir como base não amplia as
        // permissões do worker, pois ele já é gravável no perfil Worker.
        .unwrap_or_else(|| fallback.to_path_buf())
}

/// Acrescenta opções de Git sem descartar opções que já vieram no ambiente.
pub(crate) fn git_sandbox_env(existing: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let count = existing
        .get("GIT_CONFIG_COUNT")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut added = BTreeMap::new();
    added.insert(format!("GIT_CONFIG_KEY_{count}"), "gc.auto".to_string());
    added.insert(format!("GIT_CONFIG_VALUE_{count}"), "0".to_string());
    added.insert(
        format!("GIT_CONFIG_KEY_{}", count + 1),
        "maintenance.auto".to_string(),
    );
    added.insert(
        format!("GIT_CONFIG_VALUE_{}", count + 1),
        "false".to_string(),
    );
    added.insert("GIT_CONFIG_COUNT".to_string(), (count + 2).to_string());
    added
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_adapters::{Adapter, CodexAdapter, SessionSpec};
    use octryx_core::{SessionId, SessionRole};

    #[test]
    fn worker_sandbox_policy_handles_auto_os_and_none() {
        let existing = Path::new("/usr/bin/true");
        let missing = Path::new("/tmp/example-missing-sandbox-exec");
        assert_eq!(
            resolve_worker_sandbox(WorkerSandboxMode::Auto, SandboxPlatform::Other, missing)
                .unwrap()
                .info
                .kind,
            SessionSandboxKind::None
        );
        assert!(
            resolve_worker_sandbox(WorkerSandboxMode::Os, SandboxPlatform::Other, existing)
                .is_err()
        );
        assert!(
            resolve_worker_sandbox(WorkerSandboxMode::Os, SandboxPlatform::Macos, missing).is_err()
        );
        assert_eq!(
            resolve_worker_sandbox(WorkerSandboxMode::None, SandboxPlatform::Macos, missing)
                .unwrap()
                .info
                .kind,
            SessionSandboxKind::None
        );
        assert_eq!(
            resolve_worker_sandbox(WorkerSandboxMode::Auto, SandboxPlatform::Macos, existing)
                .unwrap()
                .info
                .kind,
            SessionSandboxKind::MacosSeatbelt
        );
    }

    #[test]
    fn linux_worker_sandbox_requires_abi_two_and_launcher() {
        let launcher = Path::new("/usr/bin/true");
        let absent = Path::new("/tmp/example-missing-octryx-sandbox");
        assert_eq!(
            resolve_worker_sandbox(
                WorkerSandboxMode::Auto,
                SandboxPlatform::Linux { abi2: true },
                launcher
            )
            .unwrap()
            .info
            .kind,
            SessionSandboxKind::LinuxLandlock
        );
        assert_eq!(
            resolve_worker_sandbox(
                WorkerSandboxMode::Auto,
                SandboxPlatform::Linux { abi2: false },
                launcher
            )
            .unwrap()
            .info
            .kind,
            SessionSandboxKind::None
        );
        assert!(
            resolve_worker_sandbox(
                WorkerSandboxMode::Os,
                SandboxPlatform::Linux { abi2: false },
                launcher
            )
            .is_err()
        );
        assert_eq!(
            resolve_worker_sandbox(
                WorkerSandboxMode::Auto,
                SandboxPlatform::Linux { abi2: true },
                absent
            )
            .unwrap()
            .info
            .kind,
            SessionSandboxKind::None
        );
        assert!(
            resolve_worker_sandbox(
                WorkerSandboxMode::Os,
                SandboxPlatform::Linux { abi2: true },
                absent
            )
            .is_err()
        );
    }

    #[test]
    fn wrapper_resolves_bare_program_names_to_absolute_paths() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-harness");
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin, Permissions::from_mode(0o755)).unwrap();
        let path = dir.path().display().to_string();
        assert_eq!(
            resolve_program_for_wrapper("fake-harness", Some(&path)),
            bin.display().to_string()
        );
        assert_eq!(
            resolve_program_for_wrapper("/bin/sh", Some(&path)),
            "/bin/sh"
        );
        assert_eq!(
            resolve_program_for_wrapper("nao-existe-xyz", Some(&path)),
            "nao-existe-xyz"
        );
    }

    #[test]
    fn sandbox_exec_wrapper_preserves_original_program_arguments() {
        let (program, args) = apply_sandbox_exec(
            Path::new("/usr/bin/sandbox-exec"),
            Path::new("/private/tmp/example.sb"),
            "/bin/sh",
            &["-c".to_string(), "echo ok".to_string()],
        );
        assert_eq!(program, "/usr/bin/sandbox-exec");
        assert_eq!(
            args,
            ["-f", "/private/tmp/example.sb", "/bin/sh", "-c", "echo ok"]
        );
    }

    #[test]
    fn git_sandbox_env_appends_after_existing_configuration() {
        let existing = BTreeMap::from([
            ("GIT_CONFIG_COUNT".to_string(), "2".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), "*".to_string()),
            ("GIT_CONFIG_KEY_1".to_string(), "core.autocrlf".to_string()),
            ("GIT_CONFIG_VALUE_1".to_string(), "input".to_string()),
        ]);
        let added = git_sandbox_env(&existing);
        assert_eq!(added["GIT_CONFIG_COUNT"], "4");
        assert_eq!(added["GIT_CONFIG_KEY_2"], "gc.auto");
        assert_eq!(added["GIT_CONFIG_VALUE_2"], "0");
        assert_eq!(added["GIT_CONFIG_KEY_3"], "maintenance.auto");
        assert_eq!(added["GIT_CONFIG_VALUE_3"], "false");
        assert_eq!(existing["GIT_CONFIG_KEY_0"], "safe.directory");
        assert_eq!(existing["GIT_CONFIG_VALUE_1"], "input");
    }

    #[test]
    fn codex_worker_args_remain_after_sandbox_exec_wrapper() {
        let root = tempfile::tempdir().unwrap();
        let workdir = root.path().join("worktree");
        let git_common = root.path().join("repo/.git");
        let git_dir = git_common.join("worktrees/previous-worker");
        fs::create_dir_all(&workdir).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(
            workdir.join(".git"),
            format!("gitdir: {}", git_dir.display()),
        )
        .unwrap();

        let mut spec = SessionSpec::new(
            SessionId::new("worker-new").unwrap(),
            SessionRole::Worker,
            &workdir,
            root.path().join("session"),
            "/usr/bin/octryx",
            "OCTRYX_SESSION_TOKEN",
        );
        spec.managed_worktree = true;
        let plan = CodexAdapter::new().prepare(&spec).unwrap();
        let (program, args) = apply_sandbox_exec(
            Path::new("/usr/bin/sandbox-exec"),
            Path::new("/private/tmp/example-worker.sb"),
            &plan.program,
            &plan.args,
        );

        assert_eq!(program, "/usr/bin/sandbox-exec");
        assert_eq!(args[0], "-f");
        assert_eq!(args[1], "/private/tmp/example-worker.sb");
        assert_eq!(args[2], "codex");
        let codex_args = &args[3..];
        assert_eq!(codex_args, plan.args.as_slice());
        assert!(
            codex_args
                .windows(2)
                .any(|pair| { pair[0] == "-s" && pair[1] == "workspace-write" })
        );
        assert!(
            codex_args
                .iter()
                .any(|arg| { arg.starts_with("sandbox_workspace_write.writable_roots=") })
        );
    }

    #[test]
    fn sandbox_writable_grants_writes_only_to_the_worker() {
        let home = Path::new("/tmp/example-home");
        let writable = vec!["~/.grok".to_string()];
        for (kind, expected) in [
            (SandboxKind::Worker, vec![home.join(".grok")]),
            (SandboxKind::Reviewer, Vec::new()),
            (SandboxKind::Checks, Vec::new()),
        ] {
            let spec = sandbox_spec_for_worker(WorkerSandboxSpecInput {
                kind,
                workdir: Path::new("/tmp/example-work"),
                git: None,
                home,
                tmpdir: None,
                adapter: None,
                extra_writable: &writable,
                deny_read: &[],
                allow_read: &[],
                deny_network: true,
                data_dir: Path::new("/tmp/example-data"),
            });
            assert_eq!(spec.extra_writable, expected, "{kind:?}");
            assert_eq!(spec.deny_network, kind == SandboxKind::Checks, "{kind:?}");
            assert_eq!(
                spec.deny_read.contains(&home.join(".grok/auth.json")),
                kind == SandboxKind::Checks,
                "{kind:?}"
            );
        }
    }
}

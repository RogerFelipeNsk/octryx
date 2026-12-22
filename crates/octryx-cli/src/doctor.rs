//! Read-only diagnostics for the local Octryx and harness environment.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use nix::unistd::{AccessFlags, access};
use octryx_adapters::{Adapter, adapter_for_harness};
use octryx_core::api::{METHOD_RUN_LIST, SystemPingResult};
use octryx_core::{LeadSandboxMode, OctryxConfig, WorkerSandboxMode};
use serde::Serialize;
use serde_json::Value;
use tokio::process::Command;

use crate::client::{ControlClient, resolve_data_dir};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const DOCTOR_SOCKET_PATH_LIMIT_BYTES: usize = 103;
const HARNESS_NAMES: &[&str] = &["claude", "codex", "agy", "kiro-cli", "cursor-agent"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum CheckStatus {
    Ok,
    Aviso,
    Erro,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct DoctorCheck {
    check: String,
    status: CheckStatus,
    detail: String,
}

impl DoctorCheck {
    fn new(check: impl Into<String>, status: CheckStatus, detail: impl Into<String>) -> Self {
        Self {
            check: check.into(),
            status,
            detail: detail.into(),
        }
    }
}

/// Roda o diagnóstico e devolve o código de saída da CLI (0 ou 1).
pub async fn run(data_dir: Option<PathBuf>, json: bool, verbose: bool) -> Result<i32> {
    let data_dir = resolve_data_dir(data_dir)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut checks = Vec::new();

    check_harnesses(&path, &mut checks).await;

    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut hook_commands = Vec::new();
    if let Some(home) = home.as_deref() {
        inspect_global_hooks(
            &home.join(".codex/hooks.json"),
            "codex",
            &mut hook_commands,
            &mut checks,
        );
        inspect_global_hooks(
            &home.join(".claude/settings.json"),
            "claude",
            &mut hook_commands,
            &mut checks,
        );
    } else {
        checks.push(DoctorCheck::new(
            "hooks.globais",
            CheckStatus::Aviso,
            "HOME não está definido; configurações globais não foram lidas",
        ));
    }

    for (event, command) in &hook_commands {
        let Some(first) = shell_words(command).first().cloned() else {
            checks.push(DoctorCheck::new(
                format!("hook.{event}"),
                CheckStatus::Erro,
                format!("comando vazio: {command}"),
            ));
            continue;
        };
        let candidates = executable_candidates(&first, &path);
        checks.push(DoctorCheck::new(
            format!("hook.{event}.{first}"),
            if candidates.is_empty() {
                CheckStatus::Erro
            } else {
                CheckStatus::Ok
            },
            if candidates.is_empty() {
                format!("evento {event}; executável ausente no PATH: {first}; comando: {command}")
            } else {
                format!("evento {event}; comando: {command}")
            },
        ));
    }

    check_duplicate_binaries(&hook_commands, &path, &mut checks);
    check_notify(&mut checks);
    check_sandbox(&mut checks).await;

    let socket_path = data_dir.join("octryxd.sock");
    let socket_bytes = socket_path.as_os_str().as_bytes().len();
    checks.push(DoctorCheck::new(
        "daemon.socket",
        if socket_bytes > DOCTOR_SOCKET_PATH_LIMIT_BYTES {
            CheckStatus::Erro
        } else {
            CheckStatus::Ok
        },
        format!(
            "{} bytes (limite: {DOCTOR_SOCKET_PATH_LIMIT_BYTES}) em {}",
            socket_bytes,
            socket_path.display()
        ),
    ));
    check_data_dir(&data_dir, &mut checks);

    let mut daemon = inspect_daemon(&data_dir, &socket_path, &mut checks).await;
    inspect_trust_registry(&data_dir, daemon.as_mut(), &mut checks).await;

    if json {
        println!("{}", serde_json::to_string_pretty(&checks)?);
    } else {
        print_checks(&checks, verbose);
    }
    Ok(i32::from(
        checks.iter().any(|check| check.status == CheckStatus::Erro),
    ))
}

enum SandboxProbeOutcome {
    Available(String),
    Unavailable(String),
    Error(String),
}

fn evaluate_sandbox_checks(
    lead_sandbox: LeadSandboxMode,
    worker_sandbox: WorkerSandboxMode,
    probe: SandboxProbeOutcome,
) -> Vec<DoctorCheck> {
    let lead_mode = match lead_sandbox {
        LeadSandboxMode::Os => "os",
        LeadSandboxMode::None => "none",
    };
    let worker_mode = match worker_sandbox {
        WorkerSandboxMode::Auto => "auto",
        WorkerSandboxMode::Os => "os",
        WorkerSandboxMode::None => "none",
    };
    let lead_needs_os = lead_sandbox == LeadSandboxMode::Os;
    let worker_needs_os = worker_sandbox != WorkerSandboxMode::None;
    let any_needs_os = lead_needs_os || worker_needs_os;

    let mut out = Vec::new();
    match probe {
        SandboxProbeOutcome::Available(detail) => out.push(DoctorCheck::new(
            "sandbox",
            CheckStatus::Ok,
            format!("{detail} (lead={lead_mode}, worker={worker_mode})"),
        )),
        SandboxProbeOutcome::Unavailable(detail) if any_needs_os => {
            let mut blocked = Vec::new();
            let mut hints = Vec::new();
            if lead_needs_os {
                blocked.push(format!("lead (lead_sandbox={lead_mode})"));
                hints.push("use --no-sandbox ou lead_sandbox = \"none\"");
            }
            if worker_needs_os {
                blocked.push(format!(
                    "workers/revisor/checks (worker_sandbox={worker_mode})"
                ));
                hints.push("defina worker_sandbox = \"none\"");
            }
            out.push(DoctorCheck::new(
                "sandbox",
                CheckStatus::Erro,
                format!(
                    "{detail}; spawn recusado para {} ({})",
                    blocked.join(" e "),
                    hints.join("; ")
                ),
            ));
        }
        SandboxProbeOutcome::Unavailable(detail) => out.push(DoctorCheck::new(
            "sandbox",
            CheckStatus::Aviso,
            format!("{detail}; lead e workers estão com sandbox=none"),
        )),
        SandboxProbeOutcome::Error(detail) => {
            out.push(DoctorCheck::new("sandbox", CheckStatus::Erro, detail));
        }
    }

    if lead_sandbox == LeadSandboxMode::None {
        out.push(DoctorCheck::new(
            "sandbox.lead",
            CheckStatus::Aviso,
            "lead_sandbox = \"none\": lead roda sem sandbox do Octryx",
        ));
    }
    if worker_sandbox == WorkerSandboxMode::None {
        out.push(DoctorCheck::new(
            "sandbox.worker",
            CheckStatus::Aviso,
            "worker_sandbox = \"none\": workers, revisor e checks rodam sem sandbox do Octryx",
        ));
    }
    out
}

async fn check_sandbox(checks: &mut Vec<DoctorCheck>) {
    let config_path = PathBuf::from("octryx.toml");
    let (lead_sandbox, worker_sandbox) = match fs::read_to_string(&config_path) {
        Ok(raw) => match OctryxConfig::from_toml_str(&raw) {
            Ok(config) => (config.policy.lead_sandbox, config.policy.worker_sandbox),
            Err(error) => {
                checks.push(DoctorCheck::new(
                    "sandbox",
                    CheckStatus::Erro,
                    format!("octryx.toml inválido: {error}"),
                ));
                return;
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (LeadSandboxMode::default(), WorkerSandboxMode::default())
        }
        Err(error) => {
            checks.push(DoctorCheck::new(
                "sandbox",
                CheckStatus::Erro,
                format!("não foi possível ler octryx.toml: {error}"),
            ));
            return;
        }
    };

    let probe = if cfg!(target_os = "linux") {
        let daemon = crate::launcher::find_octryxd().ok();
        let launcher = daemon
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.join("octryx-sandbox")));
        match launcher.filter(|p| p.is_file()) {
            None => SandboxProbeOutcome::Unavailable(
                "octryx-sandbox ausente ao lado de octryxd".to_string(),
            ),
            Some(launcher) => match tokio::time::timeout(
                COMMAND_TIMEOUT,
                Command::new(&launcher).arg("--probe").output(),
            )
            .await
            {
                Ok(Ok(output))
                    if output.status.success()
                        && String::from_utf8_lossy(&output.stdout)
                            .trim()
                            .starts_with("landlock abi>=2") =>
                {
                    SandboxProbeOutcome::Available(format!(
                        "{}: {}",
                        launcher.display(),
                        String::from_utf8_lossy(&output.stdout).trim()
                    ))
                }
                Ok(Ok(output)) => SandboxProbeOutcome::Unavailable(format!(
                    "Landlock ABI >= 2 indisponível: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Ok(Err(error)) => SandboxProbeOutcome::Error(format!(
                    "falha ao executar {} --probe: {error}",
                    launcher.display()
                )),
                Err(_) => SandboxProbeOutcome::Error(format!(
                    "{} --probe excedeu timeout",
                    launcher.display()
                )),
            },
        }
    } else if !cfg!(target_os = "macos") {
        SandboxProbeOutcome::Unavailable(
            "sandbox de sistema indisponível nesta plataforma".to_string(),
        )
    } else {
        let path = Path::new("/usr/bin/sandbox-exec");
        if !path.is_file() {
            SandboxProbeOutcome::Unavailable(format!("sandbox-exec ausente em {}", path.display()))
        } else {
            match tokio::time::timeout(
                COMMAND_TIMEOUT,
                Command::new(path)
                    .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
                    .output(),
            )
            .await
            {
                Ok(Ok(output)) if output.status.success() => SandboxProbeOutcome::Available(
                    "sandbox-exec funcional em /usr/bin/sandbox-exec".to_string(),
                ),
                Ok(Ok(output)) => SandboxProbeOutcome::Unavailable(format!(
                    "sandbox-exec terminou com {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
                Ok(Err(error)) => {
                    SandboxProbeOutcome::Error(format!("falha ao executar sandbox-exec: {error}"))
                }
                Err(_) => SandboxProbeOutcome::Error(format!(
                    "sandbox-exec excedeu timeout de {}s",
                    COMMAND_TIMEOUT.as_secs()
                )),
            }
        }
    };

    checks.extend(evaluate_sandbox_checks(lead_sandbox, worker_sandbox, probe));
}

async fn check_harnesses(path: &std::ffi::OsStr, checks: &mut Vec<DoctorCheck>) {
    for name in HARNESS_NAMES {
        let check_name = format!("harness.{name}");
        let candidates = executable_candidates(name, path);
        let Some(binary) = candidates.first() else {
            checks.push(DoctorCheck::new(
                check_name,
                CheckStatus::Aviso,
                format!("{name} não encontrado no PATH"),
            ));
            continue;
        };
        let adapter_id = *name;
        let adapter_id = if adapter_id == "kiro-cli" {
            "kiro"
        } else {
            adapter_id
        };
        let Some(adapter) = adapter_for_harness(adapter_id) else {
            checks.push(DoctorCheck::new(
                check_name,
                CheckStatus::Aviso,
                format!(
                    "encontrado em {}; adapter sem versão testada",
                    binary.display()
                ),
            ));
            continue;
        };
        match read_harness_version(binary, adapter.as_ref()).await {
            Ok(output) => {
                let version = adapter.check_version(&output);
                let (status, detail) = match version.warning {
                    None => (
                        CheckStatus::Ok,
                        format!(
                            "{} — versão {} testada",
                            binary.display(),
                            version.tested_version
                        ),
                    ),
                    Some(warning) => (
                        CheckStatus::Aviso,
                        format!("{} — {warning}", binary.display()),
                    ),
                };
                checks.push(DoctorCheck::new(check_name, status, detail));
            }
            Err(error) => checks.push(DoctorCheck::new(
                check_name,
                CheckStatus::Aviso,
                format!("{} — {error}", binary.display()),
            )),
        }
    }
}

async fn read_harness_version(binary: &Path, adapter: &dyn Adapter) -> Result<String> {
    let mut command = Command::new(binary);
    command
        .args(adapter.version_args())
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
        .await
        .context("timeout após 5 s executando --version")??;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&output.stderr).into_owned();
    } else if !output.stderr.is_empty() {
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    if !output.status.success() {
        anyhow::bail!("--version terminou com {}: {}", output.status, text.trim());
    }
    Ok(text)
}

fn inspect_global_hooks(
    file: &Path,
    harness: &str,
    commands: &mut Vec<(String, String)>,
    checks: &mut Vec<DoctorCheck>,
) {
    let content = match fs::read_to_string(file) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            checks.push(DoctorCheck::new(
                format!("hooks.{harness}"),
                CheckStatus::Aviso,
                format!("não foi possível ler {}: {error}", file.display()),
            ));
            return;
        }
    };
    let value: Value = match serde_json::from_str(&content) {
        Ok(value) => value,
        Err(error) => {
            checks.push(DoctorCheck::new(
                format!("hooks.{harness}"),
                CheckStatus::Aviso,
                format!("JSON inválido em {}: {error}", file.display()),
            ));
            return;
        }
    };
    let root = match value.get("hooks") {
        Some(hooks) => hooks,
        None if harness == "claude" => {
            checks.push(DoctorCheck::new(
                format!("hooks.{harness}"),
                CheckStatus::Ok,
                format!("nenhuma seção hooks em {}", file.display()),
            ));
            return;
        }
        None => &value,
    };
    let Some(events) = root.as_object() else {
        checks.push(DoctorCheck::new(
            format!("hooks.{harness}"),
            CheckStatus::Aviso,
            format!("formato de hooks inválido em {}", file.display()),
        ));
        return;
    };
    let mut found = 0;
    for (event, groups) in events {
        let mut event_commands = Vec::new();
        collect_hook_commands(groups, &mut event_commands);
        for command in event_commands {
            if !commands
                .iter()
                .any(|(known_event, known)| known_event == event && known == &command)
            {
                commands.push((event.clone(), command));
                found += 1;
            }
        }
    }
    checks.push(DoctorCheck::new(
        format!("hooks.{harness}"),
        CheckStatus::Ok,
        if found == 0 {
            format!("nenhum comando de hook em {}", file.display())
        } else {
            format!("{found} comando(s) de hook lido(s) de {}", file.display())
        },
    ));
}

fn collect_hook_commands(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            if let Some(command) = object.get("command").and_then(Value::as_str) {
                out.push(command.to_string());
            }
            for child in object.values() {
                collect_hook_commands(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_hook_commands(item, out);
            }
        }
        _ => {}
    }
}

fn check_duplicate_binaries(
    hook_commands: &[(String, String)],
    path: &std::ffi::OsStr,
    checks: &mut Vec<DoctorCheck>,
) {
    let mut names: BTreeSet<String> = HARNESS_NAMES
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    for (_, command) in hook_commands {
        if let Some(first) = shell_words(command).first() {
            names.insert(first.clone());
        }
    }
    for name in names {
        let paths = executable_candidates(&name, path);
        checks.push(DoctorCheck::new(
            format!("path.duplicates.{name}"),
            if paths.len() > 1 {
                CheckStatus::Aviso
            } else {
                CheckStatus::Ok
            },
            if paths.len() > 1 {
                format!(
                    "{} executáveis na ordem do PATH: {}",
                    paths.len(),
                    paths
                        .iter()
                        .map(|path| describe_executable(path))
                        .collect::<Vec<_>>()
                        .join(" → ")
                )
            } else if let Some(path) = paths.first() {
                format!("um executável: {}", describe_executable(path))
            } else {
                "nenhum executável encontrado no PATH".to_string()
            },
        ));
    }
}

fn executable_candidates(name: &str, path: &std::ffi::OsStr) -> Vec<PathBuf> {
    let command_path = Path::new(name);
    if command_path.components().count() > 1 || command_path.is_absolute() {
        return unique_executables([command_path.to_path_buf()]);
    }
    let mut seen_directories = HashSet::new();
    let candidates = std::env::split_paths(path).filter_map(|directory| {
        let directory = if directory.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            directory
        };
        let identity = fs::canonicalize(&directory).unwrap_or_else(|_| directory.clone());
        seen_directories
            .insert(identity)
            .then(|| directory.join(name))
    });
    unique_executables(candidates)
}

fn unique_executables(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen_files = HashSet::new();
    paths
        .into_iter()
        .filter(|candidate| is_executable(candidate))
        .filter(|candidate| {
            let identity = fs::canonicalize(candidate).unwrap_or_else(|_| candidate.clone());
            seen_files.insert(identity)
        })
        .collect()
}

fn describe_executable(path: &Path) -> String {
    let metadata = fs::metadata(path);
    let size = metadata.as_ref().ok().map(|metadata| metadata.len());
    let modified = metadata
        .as_ref()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339())
        .unwrap_or_else(|| "desconhecida".to_string());
    format!(
        "{} [{} bytes; modificado: {modified}]",
        path.display(),
        size.map_or_else(|| "desconhecido".to_string(), |size| size.to_string())
    )
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut escaped = false;
    for ch in command.chars() {
        if escaped {
            word.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            } else {
                word.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => quote = Some(ch),
            ch if ch.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(ch),
        }
    }
    if escaped {
        word.push('\\');
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

fn check_notify(checks: &mut Vec<DoctorCheck>) {
    let path = PathBuf::from("octryx.toml");
    let content = match fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            checks.push(DoctorCheck::new(
                "notify",
                CheckStatus::Ok,
                "octryx.toml ausente; sem notificação configurada neste diretório",
            ));
            return;
        }
        Err(error) => {
            checks.push(DoctorCheck::new(
                "notify",
                CheckStatus::Erro,
                format!("não foi possível ler octryx.toml: {error}"),
            ));
            return;
        }
    };
    let config = match OctryxConfig::from_toml_str(&content) {
        Ok(config) => config,
        Err(error) => {
            checks.push(DoctorCheck::new(
                "notify",
                CheckStatus::Erro,
                format!("octryx.toml inválido: {error}"),
            ));
            return;
        }
    };
    let Some(command) = config.notify.command.first() else {
        checks.push(DoctorCheck::new(
            "notify",
            CheckStatus::Ok,
            "command = [] (notificações desligadas)",
        ));
        return;
    };
    let found = executable_candidates(command, &std::env::var_os("PATH").unwrap_or_default());
    checks.push(DoctorCheck::new(
        "notify",
        if found.is_empty() {
            CheckStatus::Erro
        } else {
            CheckStatus::Ok
        },
        if found.is_empty() {
            format!("executável ausente ou sem permissão de execução: {command}")
        } else {
            format!("executável disponível: {}", found[0].display())
        },
    ));
}

fn check_data_dir(data_dir: &Path, checks: &mut Vec<DoctorCheck>) {
    if !data_dir.exists() {
        check_missing_data_dir(data_dir, checks);
        return;
    }
    let result = (|| -> std::io::Result<PathBuf> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let probe = data_dir.join(format!(".octryx-doctor-{}-{now}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)?;
        let write_result = file
            .write_all(b"octryx doctor write probe")
            .and_then(|()| file.sync_all());
        drop(file);
        let remove_result = fs::remove_file(&probe);
        write_result?;
        remove_result?;
        Ok(probe)
    })();
    checks.push(match result {
        Ok(probe) => DoctorCheck::new(
            "daemon.data_dir",
            CheckStatus::Ok,
            format!("gravável; probe temporário removido ({})", probe.display()),
        ),
        Err(error) => DoctorCheck::new(
            "daemon.data_dir",
            CheckStatus::Erro,
            format!("{} não é gravável: {error}", data_dir.display()),
        ),
    });
}

fn check_missing_data_dir(data_dir: &Path, checks: &mut Vec<DoctorCheck>) {
    let ancestor = data_dir
        .ancestors()
        .find(|candidate| candidate.exists())
        .map(|candidate| {
            if candidate.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                candidate.to_path_buf()
            }
        });
    let Some(ancestor) = ancestor else {
        checks.push(DoctorCheck::new(
            "daemon.data_dir",
            CheckStatus::Erro,
            format!(
                "{} não existe e nenhum ancestral existente foi encontrado",
                data_dir.display()
            ),
        ));
        return;
    };
    let writable = fs::metadata(&ancestor)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false)
        && access(&ancestor, AccessFlags::W_OK | AccessFlags::X_OK).is_ok();
    checks.push(DoctorCheck::new(
        "daemon.data_dir",
        if writable {
            CheckStatus::Ok
        } else {
            CheckStatus::Erro
        },
        if writable {
            format!(
                "{} não existe; o daemon cria na primeira subida (ancestral gravável: {})",
                data_dir.display(),
                ancestor.display()
            )
        } else {
            format!(
                "{} não existe e o ancestral {} não é gravável",
                data_dir.display(),
                ancestor.display()
            )
        },
    ));
}

async fn inspect_daemon(
    data_dir: &Path,
    socket_path: &Path,
    checks: &mut Vec<DoctorCheck>,
) -> Option<ControlClient> {
    if socket_path.as_os_str().as_bytes().len() > DOCTOR_SOCKET_PATH_LIMIT_BYTES {
        return None;
    }
    match ControlClient::connect(data_dir).await {
        Err(error) if daemon_is_stopped(&error) || !socket_path.exists() => {
            checks.push(DoctorCheck::new(
                "daemon",
                CheckStatus::Ok,
                format!("parado; sobe sob demanda ({error:#})"),
            ));
            None
        }
        Err(error) => {
            checks.push(DoctorCheck::new(
                "daemon",
                CheckStatus::Erro,
                format!("não foi possível conectar: {error:#}"),
            ));
            None
        }
        Ok(mut client) => {
            match tokio::time::timeout(COMMAND_TIMEOUT, client.call("system.ping", Value::Null))
                .await
            {
                Err(_) => {
                    checks.push(DoctorCheck::new(
                        "daemon",
                        CheckStatus::Erro,
                        "system.ping excedeu o timeout de 5 s",
                    ));
                    None
                }
                Ok(Err(error)) => {
                    checks.push(DoctorCheck::new(
                        "daemon",
                        CheckStatus::Erro,
                        format!("system.ping falhou: {error:#}"),
                    ));
                    None
                }
                Ok(Ok(value)) => match serde_json::from_value::<SystemPingResult>(value) {
                    Err(error) => {
                        checks.push(DoctorCheck::new(
                            "daemon",
                            CheckStatus::Erro,
                            format!("resposta de system.ping inválida: {error}"),
                        ));
                        None
                    }
                    Ok(ping) => {
                        let version = env!("CARGO_PKG_VERSION");
                        let status = if ping.version == version {
                            CheckStatus::Ok
                        } else {
                            CheckStatus::Aviso
                        };
                        checks.push(DoctorCheck::new(
                            "daemon",
                            status,
                            format!(
                                "ativo; pid={}, versão={}, CLI={}, data_dir={}",
                                ping.pid,
                                ping.version,
                                version,
                                ping.data_dir.display()
                            ),
                        ));
                        Some(client)
                    }
                },
            }
        }
    }
}

fn daemon_is_stopped(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            )
        })
    })
}

async fn inspect_trust_registry(
    data_dir: &Path,
    daemon: Option<&mut ControlClient>,
    checks: &mut Vec<DoctorCheck>,
) {
    let directory = data_dir.join("trust-cleanup");
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            checks.push(DoctorCheck::new(
                "trust.pending",
                CheckStatus::Ok,
                "nenhuma entrada de confiança pendente",
            ));
            return;
        }
        Err(error) => {
            checks.push(DoctorCheck::new(
                "trust.pending",
                CheckStatus::Erro,
                format!("não foi possível ler {}: {error}", directory.display()),
            ));
            return;
        }
    };
    let mut records = Vec::new();
    for item in entries.flatten() {
        let file = item.path();
        if file.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let value: Value = match fs::read(&file)
            .map_err(anyhow::Error::from)
            .and_then(|bytes| serde_json::from_slice(&bytes).map_err(anyhow::Error::from))
        {
            Ok(value) => value,
            Err(error) => {
                checks.push(DoctorCheck::new(
                    "trust.pending",
                    CheckStatus::Erro,
                    format!("registro inválido {}: {error}", file.display()),
                ));
                continue;
            }
        };
        let inherited_run = value
            .get("run_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let values = value
            .get("entries")
            .and_then(Value::as_array)
            .or_else(|| value.as_array());
        if let Some(values) = values {
            for record in values {
                records.push((
                    file.file_stem()
                        .and_then(|name| name.to_str())
                        .unwrap_or("sessão desconhecida")
                        .to_string(),
                    record
                        .get("run_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                        .or_else(|| inherited_run.clone()),
                    record
                        .get("key")
                        .or_else(|| record.get("path"))
                        .or_else(|| record.get("config_file"))
                        .and_then(Value::as_str)
                        .unwrap_or("caminho desconhecido")
                        .to_string(),
                ));
            }
        } else {
            records.push((
                file.file_stem()
                    .and_then(|name| name.to_str())
                    .unwrap_or("sessão desconhecida")
                    .to_string(),
                inherited_run,
                value
                    .get("key")
                    .or_else(|| value.get("path"))
                    .or_else(|| value.get("config_file"))
                    .and_then(Value::as_str)
                    .unwrap_or("caminho desconhecido")
                    .to_string(),
            ));
        }
    }
    if records.is_empty() {
        checks.push(DoctorCheck::new(
            "trust.pending",
            CheckStatus::Ok,
            "nenhuma entrada de confiança pendente",
        ));
        return;
    }

    let daemon_available = daemon.is_some();
    let mut run_statuses = HashMap::new();
    let mut session_runs = HashMap::new();
    if let Some(client) = daemon {
        match tokio::time::timeout(
            COMMAND_TIMEOUT,
            client.call(
                METHOD_RUN_LIST,
                serde_json::json!({ "include_ended": true }),
            ),
        )
        .await
        {
            Ok(Ok(value)) => {
                if let Ok(runs) = serde_json::from_value::<Vec<Value>>(value) {
                    for run in runs {
                        let (Some(id), Some(status)) = (
                            run.get("run_id").and_then(Value::as_str),
                            run.get("status").and_then(Value::as_str),
                        ) else {
                            continue;
                        };
                        run_statuses.insert(id.to_string(), status.to_string());
                        if let Some(lead) = run.get("lead_session_id").and_then(Value::as_str) {
                            session_runs
                                .insert(lead.to_string(), (id.to_string(), status.to_string()));
                        }
                        if let Some(sessions) = run.get("sessions").and_then(Value::as_array) {
                            for session in sessions.iter().filter_map(Value::as_str) {
                                session_runs.insert(
                                    session.to_string(),
                                    (id.to_string(), status.to_string()),
                                );
                            }
                        }
                    }
                }
            }
            _ => {
                checks.push(DoctorCheck::new(
                    "trust.pending",
                    CheckStatus::Aviso,
                    "não foi possível consultar o estado das runs",
                ));
            }
        }
    }
    for (session, run_id, path) in records {
        let run_id = run_id.or_else(|| session_runs.get(&session).map(|(id, _)| id.clone()));
        let (status, run_detail) = match run_id.as_deref() {
            Some(run_id) => match run_statuses.get(run_id).map(String::as_str) {
                Some("ENDED") => (CheckStatus::Aviso, format!("run {run_id} encerrada")),
                Some(state) => (CheckStatus::Ok, format!("run {run_id} em {state}")),
                None if daemon_available => {
                    (CheckStatus::Aviso, format!("run {run_id} não encontrada"))
                }
                None => (
                    CheckStatus::Aviso,
                    format!("run {run_id}; daemon parado, estado não verificado"),
                ),
            },
            None => (
                CheckStatus::Aviso,
                "run associada não encontrada no registro D32".to_string(),
            ),
        };
        checks.push(DoctorCheck::new(
            format!("trust.{session}"),
            status,
            format!("{run_detail}; caminho confiado: {path}"),
        ));
    }
}

fn print_checks(checks: &[DoctorCheck], verbose: bool) {
    println!("STATUS  CHECK                         DETALHE");
    for check in checks {
        let hook_or_duplicate =
            check.check.starts_with("hook.") || check.check.starts_with("path.duplicates.");
        if !verbose && hook_or_duplicate && check.status == CheckStatus::Ok {
            continue;
        }
        let status = match check.status {
            CheckStatus::Ok => "ok",
            CheckStatus::Aviso => "aviso",
            CheckStatus::Erro => "erro",
        };
        println!("{status:<7} {:<29} {}", check.check, check.detail);
    }
}

#[cfg(test)]
mod tests {
    use super::{CheckStatus, shell_words};

    #[test]
    fn shell_words_reads_quoted_hook_executable() {
        assert_eq!(
            shell_words("'/Applications/RTK Tools/rtk' hook codex"),
            ["/Applications/RTK Tools/rtk", "hook", "codex"]
        );
    }

    #[test]
    fn status_serializes_in_expected_json_form() {
        assert_eq!(
            serde_json::to_string(&CheckStatus::Aviso).unwrap(),
            "\"aviso\""
        );
    }

    #[test]
    fn sandbox_checks_cover_lead_worker_refusal_and_none_warnings() {
        use super::{
            LeadSandboxMode, SandboxProbeOutcome, WorkerSandboxMode, evaluate_sandbox_checks,
        };

        let ok = evaluate_sandbox_checks(
            LeadSandboxMode::Os,
            WorkerSandboxMode::Auto,
            SandboxProbeOutcome::Available("sandbox-exec ok".to_string()),
        );
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].check, "sandbox");
        assert_eq!(ok[0].status, CheckStatus::Ok);
        assert!(ok[0].detail.contains("lead=os"));
        assert!(ok[0].detail.contains("worker=auto"));

        let auto_refused = evaluate_sandbox_checks(
            LeadSandboxMode::None,
            WorkerSandboxMode::Auto,
            SandboxProbeOutcome::Unavailable("Landlock ABI >= 2 indisponível".to_string()),
        );
        assert_eq!(auto_refused[0].status, CheckStatus::Erro);
        assert!(auto_refused[0].detail.contains("worker_sandbox=auto"));
        assert!(auto_refused[0].detail.contains("spawn recusado"));
        assert!(
            auto_refused
                .iter()
                .any(|c| { c.check == "sandbox.lead" && c.status == CheckStatus::Aviso })
        );

        let lead_refused = evaluate_sandbox_checks(
            LeadSandboxMode::Os,
            WorkerSandboxMode::None,
            SandboxProbeOutcome::Unavailable("indisponível".to_string()),
        );
        assert_eq!(lead_refused[0].status, CheckStatus::Erro);
        assert!(lead_refused[0].detail.contains("lead_sandbox=os"));
        assert!(lead_refused[0].detail.contains("--no-sandbox"));
        assert!(
            lead_refused
                .iter()
                .any(|c| { c.check == "sandbox.worker" && c.status == CheckStatus::Aviso })
        );

        let both_none = evaluate_sandbox_checks(
            LeadSandboxMode::None,
            WorkerSandboxMode::None,
            SandboxProbeOutcome::Unavailable("indisponível".to_string()),
        );
        assert_eq!(both_none[0].status, CheckStatus::Aviso);
        assert!(
            both_none
                .iter()
                .any(|c| c.check == "sandbox.lead" && c.status == CheckStatus::Aviso)
        );
        assert!(
            both_none
                .iter()
                .any(|c| c.check == "sandbox.worker" && c.status == CheckStatus::Aviso)
        );
    }
}

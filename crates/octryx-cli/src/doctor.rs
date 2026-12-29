//! Read-only diagnostics for the local Octryx and harness environment.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use nix::unistd::{AccessFlags, access};
use octryx_adapters::{Adapter, adapter_for_harness};
use octryx_core::api::{METHOD_RUN_LIST, SystemPingResult, executable_identity};
use octryx_core::{LeadSandboxMode, OctryxConfig, WorkerSandboxMode};
use serde::Serialize;
use serde_json::Value;
use tokio::process::Command;

use crate::client::{ControlClient, resolve_data_dir};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const CPU_SAMPLE_WINDOW: Duration = Duration::from_millis(500);
const CPU_WARN_PERCENT: f64 = 50.0;
const WORKTREE_SCAN_TIMEOUT: Duration = Duration::from_secs(5);
const WORKTREE_WARN_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const PAUSED_RUN_WARN_DAYS: i64 = 7;
const DOCTOR_SOCKET_PATH_LIMIT_BYTES: usize = 103;
const HARNESS_NAMES: &[&str] = &["claude", "codex", "agy", "kiro-cli", "cursor-agent"];

enum DaemonState {
    Running(Box<(ControlClient, SystemPingResult)>),
    Stopped,
    Unavailable,
}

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

pub async fn permissions(data_dir: Option<PathBuf>, json: bool) -> Result<()> {
    let mut client = ControlClient::connect(&resolve_data_dir(data_dir)?).await?;
    let report = tokio::time::timeout(
        COMMAND_TIMEOUT,
        client.call("doctor.permissions", Value::Null),
    )
    .await
    .context("tempo esgotado ao consultar permissões")??;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!(
        "Permissões em {} eventos recentes",
        report["events_scanned"]
    );
    let signals = report["signals"]
        .as_object()
        .context("resposta inválida do daemon")?;
    if signals.is_empty() {
        println!("Nenhum sinal de permissão registrado nessa janela.");
    }
    for (key, label) in [
        ("policy_ask", "Octryx pediu aprovação"),
        ("requested", "Pedidos abertos no período"),
        ("expired", "Prazo do hook esgotado"),
        ("decided", "Decisões humanas"),
        ("cancelled", "Pedidos cancelados"),
        ("write_scope", "Escrita fora do escopo do worker"),
        ("protected_path", "Caminho protegido"),
        ("git_policy", "Git bloqueado por regra do Octryx"),
        ("policy_deny", "Outras recusas do Octryx"),
        ("hook_failure", "Falha no hook"),
        (
            "claude_keychain",
            "Claude não conseguiu salvar o login no Chaves do macOS. O sandbox pode bloquear a gravação. Rode claude doctor e renove o login fora do Octryx",
        ),
        ("kiro_prompt", "Menu de permissão do Kiro"),
        ("osc_prompt", "Permissão sinalizada pelo terminal"),
        (
            "possible_git_access",
            "Possível erro de acesso a .git nos checks",
        ),
        (
            "possible_os_access",
            "Possível restrição do sistema ou sandbox nos checks",
        ),
    ] {
        if let Some(n) = signals.get(key) {
            println!("{n:>6}  {label}");
        }
    }
    println!(
        "Consulte a fila atual com octryx approvals. Erros nos checks são indícios e exigem confirmação."
    );
    Ok(())
}

/// Roda o diagnóstico e devolve o código de saída da CLI (0 ou 1).
pub async fn run(
    data_dir: Option<PathBuf>,
    json: bool,
    verbose: bool,
    no_harness_exec: bool,
) -> Result<i32> {
    let data_dir = resolve_data_dir(data_dir)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut checks = Vec::new();

    check_harnesses(&path, &mut checks, no_harness_exec).await;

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

    let daemon_state = inspect_daemon(&data_dir, &socket_path, &mut checks).await;
    match daemon_state {
        DaemonState::Running(boxed) => {
            let (mut client, ping) = *boxed;
            check_daemon_binary(&ping, &path, &mut checks);
            check_daemon_cpu(&mut client, &ping, &mut checks).await;
            let fetched = fetch_runs(&mut client).await;
            check_paused_runs(fetched.as_deref(), true, Utc::now(), &mut checks);
            inspect_trust_registry(&data_dir, true, fetched.as_deref(), &mut checks);
        }
        DaemonState::Stopped => {
            checks.push(DoctorCheck::new(
                "daemon.binary",
                CheckStatus::Ok,
                "não verificado (daemon parado)",
            ));
            checks.push(DoctorCheck::new(
                "daemon.cpu",
                CheckStatus::Ok,
                "não verificado (daemon parado)",
            ));
            checks.push(DoctorCheck::new(
                "runs.paused",
                CheckStatus::Ok,
                "não verificado (daemon parado)",
            ));
            inspect_trust_registry(&data_dir, false, None, &mut checks);
        }
        DaemonState::Unavailable => {
            checks.push(DoctorCheck::new(
                "daemon.binary",
                CheckStatus::Ok,
                "não verificado (daemon indisponível)",
            ));
            checks.push(DoctorCheck::new(
                "daemon.cpu",
                CheckStatus::Ok,
                "não verificado (daemon indisponível)",
            ));
            checks.push(DoctorCheck::new(
                "runs.paused",
                CheckStatus::Ok,
                "não verificado (daemon indisponível)",
            ));
            inspect_trust_registry(&data_dir, false, None, &mut checks);
        }
    }
    check_worktrees_size(
        &data_dir.join("worktrees"),
        WORKTREE_SCAN_TIMEOUT,
        WORKTREE_WARN_BYTES,
        &mut checks,
    );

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
    let (lead_sandbox, worker_sandbox) = match OctryxConfig::load_project(std::path::Path::new("."))
    {
        Ok(config) => {
            let strict = config.policy.sandbox_profile == octryx_core::SandboxProfile::Strict;
            let grants = &config.sandbox.strict;
            let domains = if strict {
                Some(&grants.domains)
            } else {
                config.policy.network_domains.as_ref()
            };
            let mode = if strict {
                format!(
                    "strict, leitura={:?}, escrita={:?}",
                    grants.read, grants.write
                )
            } else {
                String::from("standard")
            };
            let net = match domains {
                Some(list) => match octryx_netproxy::DomainRules::new(list) {
                    Ok(_) => format!("proxy, domínios={list:?}"),
                    Err(err) => {
                        checks.push(DoctorCheck::new(
                            "sandbox.network",
                            CheckStatus::Erro,
                            err.to_string(),
                        ));
                        return;
                    }
                },
                None => "sem proxy".to_owned(),
            };
            checks.push(DoctorCheck::new(
                "sandbox.profile",
                CheckStatus::Ok,
                format!(
                    "{mode}, {net}, caches isolados={}",
                    strict || config.policy.isolate_caches
                ),
            ));
            (config.policy.lead_sandbox, config.policy.worker_sandbox)
        }
        Err(error) => {
            checks.push(DoctorCheck::new(
                "sandbox",
                CheckStatus::Erro,
                format!("octryx.toml inválido: {error}"),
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

async fn check_harnesses(
    path: &std::ffi::OsStr,
    checks: &mut Vec<DoctorCheck>,
    no_harness_exec: bool,
) {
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
        if no_harness_exec {
            checks.push(DoctorCheck::new(
                check_name,
                CheckStatus::Ok,
                format!(
                    "{} — versão não consultada (--no-harness-exec)",
                    binary.display()
                ),
            ));
            continue;
        }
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

pub(crate) async fn read_harness_version(binary: &Path, adapter: &dyn Adapter) -> Result<String> {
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

pub(crate) fn executable_candidates(name: &str, path: &std::ffi::OsStr) -> Vec<PathBuf> {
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
    let config = match OctryxConfig::load_project(std::path::Path::new(".")) {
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
) -> DaemonState {
    if socket_path.as_os_str().as_bytes().len() > DOCTOR_SOCKET_PATH_LIMIT_BYTES {
        return DaemonState::Unavailable;
    }
    match ControlClient::connect(data_dir).await {
        Err(error) if daemon_is_stopped(&error) || !socket_path.exists() => {
            checks.push(DoctorCheck::new(
                "daemon",
                CheckStatus::Ok,
                format!("parado; sobe sob demanda ({error:#})"),
            ));
            DaemonState::Stopped
        }
        Err(error) => {
            checks.push(DoctorCheck::new(
                "daemon",
                CheckStatus::Erro,
                format!("não foi possível conectar: {error:#}"),
            ));
            DaemonState::Unavailable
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
                    DaemonState::Unavailable
                }
                Ok(Err(error)) => {
                    checks.push(DoctorCheck::new(
                        "daemon",
                        CheckStatus::Erro,
                        format!("system.ping falhou: {error:#}"),
                    ));
                    DaemonState::Unavailable
                }
                Ok(Ok(value)) => match serde_json::from_value::<SystemPingResult>(value) {
                    Err(error) => {
                        checks.push(DoctorCheck::new(
                            "daemon",
                            CheckStatus::Erro,
                            format!("resposta de system.ping inválida: {error}"),
                        ));
                        DaemonState::Unavailable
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
                        DaemonState::Running(Box::new((client, ping)))
                    }
                },
            }
        }
    }
}

fn resolve_installed_octryxd(path: &std::ffi::OsStr) -> Option<PathBuf> {
    let candidate = crate::launcher::find_octryxd().ok()?;
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return candidate.is_file().then_some(candidate);
    }
    executable_candidates("octryxd", path).into_iter().next()
}

fn check_daemon_binary(
    ping: &SystemPingResult,
    path: &std::ffi::OsStr,
    checks: &mut Vec<DoctorCheck>,
) {
    let installed = resolve_installed_octryxd(path);
    let installed_id = installed.as_deref().and_then(executable_identity);
    checks.push(evaluate_daemon_binary(
        ping,
        env!("CARGO_PKG_VERSION"),
        installed.as_deref(),
        installed_id.as_deref(),
    ));
}

fn evaluate_daemon_binary(
    ping: &SystemPingResult,
    cli_version: &str,
    installed_path: Option<&Path>,
    installed_id: Option<&str>,
) -> DoctorCheck {
    const FIX: &str = "rode `octryx stop --all` e reabra";
    if ping.version != cli_version {
        return DoctorCheck::new(
            "daemon.binary",
            CheckStatus::Aviso,
            format!(
                "daemon na versão {} e CLI na {cli_version}; {FIX}",
                ping.version
            ),
        );
    }
    let Some(daemon_id) = ping.exe_id.as_deref() else {
        return DoctorCheck::new(
            "daemon.binary",
            CheckStatus::Aviso,
            format!("daemon antigo não informou identidade do executável no system.ping; {FIX}"),
        );
    };
    let Some(installed_path) = installed_path else {
        return DoctorCheck::new(
            "daemon.binary",
            CheckStatus::Aviso,
            "octryxd instalado não encontrado para comparar com o daemon em execução",
        );
    };
    let Some(installed_id) = installed_id else {
        return DoctorCheck::new(
            "daemon.binary",
            CheckStatus::Aviso,
            format!(
                "não foi possível ler a identidade do executável instalado ({})",
                installed_path.display()
            ),
        );
    };
    if daemon_id != installed_id {
        let daemon_exe = ping
            .exe_path
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "desconhecido".to_string());
        return DoctorCheck::new(
            "daemon.binary",
            CheckStatus::Aviso,
            format!(
                "binário do daemon ({daemon_exe}) difere do octryxd instalado ({}); {FIX}",
                installed_path.display()
            ),
        );
    }
    DoctorCheck::new(
        "daemon.binary",
        CheckStatus::Ok,
        format!(
            "versão e executável coincidem com {}",
            installed_path.display()
        ),
    )
}

async fn check_daemon_cpu(
    client: &mut ControlClient,
    ping: &SystemPingResult,
    checks: &mut Vec<DoctorCheck>,
) {
    if let Some(cpu1) = ping.cpu_time_us {
        let start = Instant::now();
        tokio::time::sleep(CPU_SAMPLE_WINDOW).await;
        let result =
            tokio::time::timeout(COMMAND_TIMEOUT, client.call("system.ping", Value::Null)).await;
        let elapsed = start.elapsed();
        let cpu2 = match result {
            Ok(Ok(value)) => serde_json::from_value::<SystemPingResult>(value)
                .ok()
                .and_then(|p| p.cpu_time_us),
            _ => None,
        };
        let Some(cpu2) = cpu2 else {
            checks.push(DoctorCheck::new(
                "daemon.cpu",
                CheckStatus::Aviso,
                format!(
                    "não foi possível concluir medição de CPU do daemon (pid={})",
                    ping.pid
                ),
            ));
            return;
        };
        checks.push(evaluate_daemon_cpu(ping.pid, cpu1, cpu2, elapsed));
        return;
    }

    let Some(cpu1) = read_process_cpu_time_us(ping.pid).await else {
        checks.push(DoctorCheck::new(
            "daemon.cpu",
            CheckStatus::Ok,
            format!(
                "não verificado (daemon antigo sem cpu_time_us; não foi possível ler CPU do pid={})",
                ping.pid
            ),
        ));
        return;
    };
    let start = Instant::now();
    tokio::time::sleep(CPU_SAMPLE_WINDOW).await;
    let Some(cpu2) = read_process_cpu_time_us(ping.pid).await else {
        checks.push(DoctorCheck::new(
            "daemon.cpu",
            CheckStatus::Ok,
            format!(
                "não verificado (daemon antigo sem cpu_time_us; segunda leitura do pid={} falhou)",
                ping.pid
            ),
        ));
        return;
    };
    checks.push(evaluate_daemon_cpu(ping.pid, cpu1, cpu2, start.elapsed()));
}

fn evaluate_daemon_cpu(pid: u32, cpu1_us: u64, cpu2_us: u64, elapsed: Duration) -> DoctorCheck {
    let elapsed_us = elapsed.as_micros();
    if elapsed_us == 0 {
        return DoctorCheck::new(
            "daemon.cpu",
            CheckStatus::Ok,
            format!("não verificado (janela de medição vazia; pid={pid})"),
        );
    }
    let delta_us = cpu2_us.saturating_sub(cpu1_us);
    let pct = (delta_us as f64 / elapsed_us as f64) * 100.0;
    let window_ms = elapsed.as_millis();
    if pct > CPU_WARN_PERCENT {
        DoctorCheck::new(
            "daemon.cpu",
            CheckStatus::Aviso,
            format!(
                "CPU alta: {pct:.1}% na janela de {window_ms} ms (limite: {CPU_WARN_PERCENT:.0}%, pid={pid})"
            ),
        )
    } else {
        DoctorCheck::new(
            "daemon.cpu",
            CheckStatus::Ok,
            format!("{pct:.1}% na janela de {window_ms} ms (pid={pid})"),
        )
    }
}

async fn read_process_cpu_time_us(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let ticks = nix::unistd::sysconf(nix::unistd::SysconfVar::CLK_TCK)
            .ok()
            .flatten()
            .and_then(|v| u64::try_from(v).ok())
            .filter(|v| *v > 0)
            .unwrap_or(100);
        parse_proc_stat_cpu_us(&stat, ticks)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut command = Command::new("ps");
        command
            .args(["-o", "time=", "-p", &pid.to_string()])
            .kill_on_drop(true)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let output = tokio::time::timeout(COMMAND_TIMEOUT, command.output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_ps_cpu_time_us(&String::from_utf8_lossy(&output.stdout))
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_stat_cpu_us(content: &str, ticks_per_sec: u64) -> Option<u64> {
    if ticks_per_sec == 0 {
        return None;
    }
    let after_comm = content.rfind(')')?.checked_add(1)?;
    let fields: Vec<&str> = content.get(after_comm..)?.split_whitespace().collect();
    // Após "(comm)", field 3 (state) é índice 0; utime=14 -> 11, stime=15 -> 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    let total_ticks = u128::from(utime.saturating_add(stime));
    let us = total_ticks
        .checked_mul(1_000_000)?
        .checked_div(u128::from(ticks_per_sec))?;
    u64::try_from(us).ok()
}

#[cfg(any(not(target_os = "linux"), test))]
fn parse_ps_cpu_time_us(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (days, rest) = match trimmed.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, trimmed),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, minutes, sec_part) = match parts.as_slice() {
        [m, s] => (0u64, m.parse::<u64>().ok()?, *s),
        [h, m, s] => (h.parse::<u64>().ok()?, m.parse::<u64>().ok()?, *s),
        _ => return None,
    };
    let (whole_sec, frac_us) = match sec_part.split_once('.') {
        Some((s, frac)) => {
            let secs = s.parse::<u64>().ok()?;
            let mut us_str = String::with_capacity(6);
            for ch in frac.chars().take(6) {
                if !ch.is_ascii_digit() {
                    return None;
                }
                us_str.push(ch);
            }
            while us_str.len() < 6 {
                us_str.push('0');
            }
            (secs, us_str.parse::<u64>().ok()?)
        }
        None => (sec_part.parse::<u64>().ok()?, 0),
    };
    let total_secs = days
        .checked_mul(86_400)?
        .checked_add(hours.checked_mul(3_600)?)?
        .checked_add(minutes.checked_mul(60)?)?
        .checked_add(whole_sec)?;
    total_secs.checked_mul(1_000_000)?.checked_add(frac_us)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct WorktreeScan {
    total_bytes: u64,
    worktrees: Vec<(String, u64)>,
    partial: bool,
    skipped_errors: usize,
}

fn scan_worktrees(worktrees_dir: &Path, timeout: Duration) -> Result<WorktreeScan, DoctorCheck> {
    let root_meta = match fs::symlink_metadata(worktrees_dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(DoctorCheck::new(
                "worktrees.size",
                CheckStatus::Ok,
                format!("nenhum worktree gerenciado em {}", worktrees_dir.display()),
            ));
        }
        Err(error) => {
            return Err(DoctorCheck::new(
                "worktrees.size",
                CheckStatus::Erro,
                format!("não foi possível ler {}: {error}", worktrees_dir.display()),
            ));
        }
    };
    if root_meta.file_type().is_symlink() {
        return Err(DoctorCheck::new(
            "worktrees.size",
            CheckStatus::Aviso,
            format!(
                "{} é um link simbólico; não foi seguido",
                worktrees_dir.display()
            ),
        ));
    }
    if !root_meta.is_dir() {
        return Err(DoctorCheck::new(
            "worktrees.size",
            CheckStatus::Erro,
            format!("{} não é um diretório", worktrees_dir.display()),
        ));
    }

    let deadline = Instant::now() + timeout;
    let mut scan = WorktreeScan::default();
    let mut seen_inodes = HashSet::new();

    let entries = match fs::read_dir(worktrees_dir) {
        Ok(entries) => entries,
        Err(error) => {
            return Err(DoctorCheck::new(
                "worktrees.size",
                CheckStatus::Erro,
                format!(
                    "não foi possível listar {}: {error}",
                    worktrees_dir.display()
                ),
            ));
        }
    };

    for entry in entries {
        if Instant::now() >= deadline {
            scan.partial = true;
            break;
        }
        let Ok(entry) = entry else {
            scan.skipped_errors += 1;
            continue;
        };
        let child_path = entry.path();
        let meta = match fs::symlink_metadata(&child_path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                scan.skipped_errors += 1;
                continue;
            }
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let mut dir_bytes = meta.blocks().saturating_mul(512);
            let mut stack = vec![child_path];
            while let Some(dir) = stack.pop() {
                if Instant::now() >= deadline {
                    scan.partial = true;
                    break;
                }
                let children = match fs::read_dir(&dir) {
                    Ok(children) => children,
                    Err(_) => {
                        scan.skipped_errors += 1;
                        continue;
                    }
                };
                for child in children {
                    if Instant::now() >= deadline {
                        scan.partial = true;
                        break;
                    }
                    let Ok(child) = child else {
                        scan.skipped_errors += 1;
                        continue;
                    };
                    let path = child.path();
                    let child_meta = match fs::symlink_metadata(&path) {
                        Ok(m) => m,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                        Err(_) => {
                            scan.skipped_errors += 1;
                            continue;
                        }
                    };
                    let child_ft = child_meta.file_type();
                    if child_ft.is_symlink() {
                        continue;
                    }
                    if child_ft.is_dir() {
                        dir_bytes =
                            dir_bytes.saturating_add(child_meta.blocks().saturating_mul(512));
                        stack.push(path);
                    } else if child_ft.is_file() {
                        if child_meta.nlink() > 1
                            && !seen_inodes.insert((child_meta.dev(), child_meta.ino()))
                        {
                            continue;
                        }
                        dir_bytes =
                            dir_bytes.saturating_add(child_meta.blocks().saturating_mul(512));
                    }
                }
                if scan.partial {
                    break;
                }
            }
            scan.total_bytes = scan.total_bytes.saturating_add(dir_bytes);
            scan.worktrees.push((name, dir_bytes));
            if scan.partial {
                break;
            }
        } else if ft.is_file() {
            if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                continue;
            }
            scan.total_bytes = scan
                .total_bytes
                .saturating_add(meta.blocks().saturating_mul(512));
        }
    }

    scan.worktrees
        .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(scan)
}

fn check_worktrees_size(
    worktrees_dir: &Path,
    timeout: Duration,
    warn_threshold_bytes: u64,
    checks: &mut Vec<DoctorCheck>,
) {
    let scan = match scan_worktrees(worktrees_dir, timeout) {
        Ok(scan) => scan,
        Err(check) => {
            checks.push(check);
            return;
        }
    };
    checks.push(evaluate_worktrees_scan(
        &scan,
        timeout,
        warn_threshold_bytes,
    ));
}

fn evaluate_worktrees_scan(
    scan: &WorktreeScan,
    timeout: Duration,
    warn_threshold_bytes: u64,
) -> DoctorCheck {
    let count = scan.worktrees.len();
    let label = if count == 1 { "worktree" } else { "worktrees" };
    let mut detail = format!("total {} ({count} {label})", format_bytes(scan.total_bytes));
    if !scan.worktrees.is_empty() {
        let top: Vec<String> = scan
            .worktrees
            .iter()
            .take(3)
            .map(|(name, bytes)| format!("{name} ({})", format_bytes(*bytes)))
            .collect();
        detail.push_str(&format!("; maiores: {}", top.join(", ")));
    }
    if scan.partial {
        detail.push_str(&format!(
            "; resultado parcial (limite de {} s atingido)",
            timeout.as_secs()
        ));
    }
    if scan.skipped_errors > 0 {
        detail.push_str(&format!("; {} erro(s) de leitura", scan.skipped_errors));
    }
    let over_limit = scan.total_bytes > warn_threshold_bytes;
    if over_limit {
        detail.push_str(&format!(
            "; acima de {} — considere rodar `octryx clean`",
            format_bytes(warn_threshold_bytes)
        ));
    }
    DoctorCheck::new(
        "worktrees.size",
        if over_limit || scan.partial {
            CheckStatus::Aviso
        } else {
            CheckStatus::Ok
        },
        detail,
    )
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", b / GIB)
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", b / MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

async fn fetch_runs(client: &mut ControlClient) -> Option<Vec<Value>> {
    match tokio::time::timeout(
        COMMAND_TIMEOUT,
        client.call(
            METHOD_RUN_LIST,
            serde_json::json!({ "include_ended": true }),
        ),
    )
    .await
    {
        Ok(Ok(value)) => serde_json::from_value::<Vec<Value>>(value).ok(),
        _ => None,
    }
}

fn check_paused_runs(
    runs: Option<&[Value]>,
    daemon_available: bool,
    now: DateTime<Utc>,
    checks: &mut Vec<DoctorCheck>,
) {
    if !daemon_available {
        return;
    }
    let Some(runs) = runs else {
        checks.push(DoctorCheck::new(
            "runs.paused",
            CheckStatus::Aviso,
            "não foi possível consultar o estado das runs",
        ));
        return;
    };
    let cutoff = now - chrono::Duration::days(PAUSED_RUN_WARN_DAYS);
    let mut stale: Vec<(DateTime<Utc>, String, String)> = Vec::new();
    let mut recent_paused = 0usize;
    for run in runs {
        if run.get("status").and_then(Value::as_str) != Some("PAUSED") {
            continue;
        }
        let Some(run_id) = run.get("run_id").and_then(Value::as_str) else {
            continue;
        };
        let Some(paused_at_raw) = run
            .get("manifest")
            .and_then(|m| m.get("paused_at"))
            .and_then(Value::as_str)
        else {
            recent_paused += 1;
            continue;
        };
        let Ok(paused_at) = DateTime::parse_from_rfc3339(paused_at_raw) else {
            recent_paused += 1;
            continue;
        };
        let paused_at = paused_at.with_timezone(&Utc);
        if paused_at < cutoff {
            let profile = run
                .get("manifest")
                .and_then(|m| m.get("lead"))
                .and_then(|l| l.get("profile"))
                .and_then(Value::as_str)
                .filter(|p| !p.trim().is_empty())
                .unwrap_or("<perfil>");
            stale.push((paused_at, run_id.to_string(), profile.to_string()));
        } else {
            recent_paused += 1;
        }
    }
    if stale.is_empty() {
        let detail = if recent_paused == 0 {
            format!("nenhuma run pausada há mais de {PAUSED_RUN_WARN_DAYS} dias")
        } else {
            format!(
                "nenhuma run pausada há mais de {PAUSED_RUN_WARN_DAYS} dias ({recent_paused} pausada(s) recente(s))"
            )
        };
        checks.push(DoctorCheck::new("runs.paused", CheckStatus::Ok, detail));
        return;
    }
    stale.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let items: Vec<String> = stale
        .iter()
        .map(|(paused_at, run_id, profile)| {
            let days = now.signed_duration_since(*paused_at).num_days();
            format!(
                "{run_id} ({days}d; retomar: octryx {profile} --resume {run_id}; encerrar: octryx end {run_id})"
            )
        })
        .collect();
    checks.push(DoctorCheck::new(
        "runs.paused",
        CheckStatus::Aviso,
        format!(
            "{} run(s) pausada(s) há mais de {PAUSED_RUN_WARN_DAYS} dias: {}",
            stale.len(),
            items.join(", ")
        ),
    ));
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

fn inspect_trust_registry(
    data_dir: &Path,
    daemon_available: bool,
    runs: Option<&[Value]>,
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

    let mut run_statuses = HashMap::new();
    let mut session_runs = HashMap::new();
    if daemon_available {
        if let Some(runs) = runs {
            for run in runs {
                let (Some(id), Some(status)) = (
                    run.get("run_id").and_then(Value::as_str),
                    run.get("status").and_then(Value::as_str),
                ) else {
                    continue;
                };
                run_statuses.insert(id.to_string(), status.to_string());
                if let Some(lead) = run.get("lead_session_id").and_then(Value::as_str) {
                    session_runs.insert(lead.to_string(), (id.to_string(), status.to_string()));
                }
                if let Some(sessions) = run.get("sessions").and_then(Value::as_array) {
                    for session in sessions.iter().filter_map(Value::as_str) {
                        session_runs
                            .insert(session.to_string(), (id.to_string(), status.to_string()));
                    }
                }
            }
        } else {
            checks.push(DoctorCheck::new(
                "trust.pending",
                CheckStatus::Aviso,
                "não foi possível consultar o estado das runs",
            ));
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
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use chrono::{DateTime, Utc};
    use octryx_core::api::SystemPingResult;
    use serde_json::json;
    use tempfile::TempDir;

    use super::{
        CheckStatus, WORKTREE_WARN_BYTES, WorktreeScan, check_paused_runs, evaluate_daemon_binary,
        evaluate_daemon_cpu, evaluate_worktrees_scan, parse_proc_stat_cpu_us, parse_ps_cpu_time_us,
        scan_worktrees, shell_words,
    };

    fn sample_ping(
        version: &str,
        exe_id: Option<&str>,
        cpu_time_us: Option<u64>,
    ) -> SystemPingResult {
        SystemPingResult {
            version: version.to_string(),
            uptime_ms: 1000,
            data_dir: PathBuf::from("/tmp/data"),
            pid: 42,
            exe_path: exe_id.map(|_| PathBuf::from("/tmp/bin/octryxd")),
            exe_id: exe_id.map(ToOwned::to_owned),
            cpu_time_us,
        }
    }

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

    #[test]
    fn daemon_binary_checks_version_identity_and_old_daemon() {
        let installed = Path::new("/opt/octryx/octryxd");
        let ok = evaluate_daemon_binary(
            &sample_ping("0.1.6", Some("1:2:3:4.0"), None),
            "0.1.6",
            Some(installed),
            Some("1:2:3:4.0"),
        );
        assert_eq!(ok.status, CheckStatus::Ok);

        let diff_ver = evaluate_daemon_binary(
            &sample_ping("0.1.5", Some("1:2:3:4.0"), None),
            "0.1.6",
            Some(installed),
            Some("1:2:3:4.0"),
        );
        assert_eq!(diff_ver.status, CheckStatus::Aviso);
        assert!(diff_ver.detail.contains("octryx stop --all"));

        let diff_exe = evaluate_daemon_binary(
            &sample_ping("0.1.6", Some("1:99:3:4.0"), None),
            "0.1.6",
            Some(installed),
            Some("1:2:3:4.0"),
        );
        assert_eq!(diff_exe.status, CheckStatus::Aviso);
        assert!(diff_exe.detail.contains("octryx stop --all"));

        let old_daemon = evaluate_daemon_binary(
            &sample_ping("0.1.6", None, None),
            "0.1.6",
            Some(installed),
            Some("1:2:3:4.0"),
        );
        assert_eq!(old_daemon.status, CheckStatus::Aviso);
        assert!(old_daemon.detail.contains("daemon antigo"));
        assert!(old_daemon.detail.contains("octryx stop --all"));

        let missing_installed = evaluate_daemon_binary(
            &sample_ping("0.1.6", Some("1:2:3:4.0"), None),
            "0.1.6",
            None,
            None,
        );
        assert_eq!(missing_installed.status, CheckStatus::Aviso);
    }

    #[test]
    fn daemon_cpu_warns_strictly_above_50_percent() {
        let low = evaluate_daemon_cpu(42, 0, 100_000, Duration::from_millis(500));
        assert_eq!(low.status, CheckStatus::Ok);

        let exact = evaluate_daemon_cpu(42, 0, 250_000, Duration::from_millis(500));
        assert_eq!(exact.status, CheckStatus::Ok);

        let high = evaluate_daemon_cpu(42, 100_000, 400_000, Duration::from_millis(500));
        assert_eq!(high.status, CheckStatus::Aviso);
        assert!(high.detail.contains("60.0%"));
        assert!(high.detail.contains("CPU alta"));

        let zero_window = evaluate_daemon_cpu(42, 0, 100, Duration::ZERO);
        assert_eq!(zero_window.status, CheckStatus::Ok);
        assert!(zero_window.detail.contains("não verificado"));
    }

    #[test]
    fn parses_linux_proc_stat_and_macos_ps_cpu_times() {
        let stat = "1234 (octryxd (v2)) S 1 1 1 0 -1 4194304 10 0 0 0 150 50 999 999 20 0 1 0 0";
        assert_eq!(parse_proc_stat_cpu_us(stat, 100), Some(2_000_000));
        assert_eq!(parse_proc_stat_cpu_us("invalid", 100), None);

        assert_eq!(parse_ps_cpu_time_us("0:01.23\n"), Some(1_230_000));
        assert_eq!(parse_ps_cpu_time_us("1:02:03.4"), Some(3_723_400_000));
        assert_eq!(parse_ps_cpu_time_us("2-01:00:00"), Some(176_400_000_000));
        assert_eq!(parse_ps_cpu_time_us("bad"), None);
    }

    #[test]
    fn worktrees_scan_skips_symlinks_dedups_hardlinks_and_respects_timeout() {
        let tmp = TempDir::new().unwrap();
        let outside = tmp.path().join("outside");
        let worktrees = tmp.path().join("worktrees");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(worktrees.join("wt-a")).unwrap();
        fs::create_dir_all(worktrees.join("wt-b")).unwrap();

        let huge_outside = outside.join("huge.bin");
        fs::write(&huge_outside, vec![0u8; 2 * 1024 * 1024]).unwrap();

        let shared = worktrees.join("wt-a/shared.bin");
        fs::write(&shared, vec![1u8; 16 * 1024]).unwrap();
        fs::hard_link(&shared, worktrees.join("wt-b/shared.bin")).unwrap();
        symlink(&huge_outside, worktrees.join("wt-a/link-to-huge")).unwrap();
        symlink(&outside, worktrees.join("wt-a/link-to-outside-dir")).unwrap();
        symlink(&outside, worktrees.join("link-at-root")).unwrap();

        let scan = scan_worktrees(&worktrees, Duration::from_secs(5)).unwrap();
        assert!(!scan.partial);
        assert_eq!(scan.worktrees.len(), 2);
        assert!(
            scan.total_bytes < 512 * 1024,
            "symlink externo contado: {} bytes",
            scan.total_bytes
        );

        let partial = scan_worktrees(&worktrees, Duration::ZERO).unwrap();
        assert!(partial.partial);
        let partial_check =
            evaluate_worktrees_scan(&partial, Duration::from_secs(5), WORKTREE_WARN_BYTES);
        assert_eq!(partial_check.status, CheckStatus::Aviso);
        assert!(partial_check.detail.contains("resultado parcial"));
        assert!(partial_check.detail.contains("5 s"));

        let link_root = tmp.path().join("worktrees-link");
        symlink(&outside, &link_root).unwrap();
        let err_check = scan_worktrees(&link_root, Duration::from_secs(5)).unwrap_err();
        assert_eq!(err_check.status, CheckStatus::Aviso);
        assert!(err_check.detail.contains("link simbólico"));
    }

    #[test]
    fn evaluate_worktrees_scan_lists_top_3_and_warns_above_10_gib() {
        let scan = WorktreeScan {
            total_bytes: WORKTREE_WARN_BYTES + 1,
            worktrees: vec![
                ("wt-1".into(), 5 * 1024 * 1024 * 1024),
                ("wt-2".into(), 3 * 1024 * 1024 * 1024),
                ("wt-3".into(), 2 * 1024 * 1024 * 1024),
                ("wt-4".into(), 1024),
            ],
            partial: false,
            skipped_errors: 0,
        };
        let check = evaluate_worktrees_scan(&scan, Duration::from_secs(5), WORKTREE_WARN_BYTES);
        assert_eq!(check.status, CheckStatus::Aviso);
        assert!(check.detail.contains("wt-1"));
        assert!(check.detail.contains("wt-2"));
        assert!(check.detail.contains("wt-3"));
        assert!(!check.detail.contains("wt-4"));
        assert!(check.detail.contains("octryx clean"));

        let ok_scan = WorktreeScan {
            total_bytes: WORKTREE_WARN_BYTES,
            worktrees: vec![("wt-1".into(), WORKTREE_WARN_BYTES)],
            partial: false,
            skipped_errors: 0,
        };
        let ok_check =
            evaluate_worktrees_scan(&ok_scan, Duration::from_secs(5), WORKTREE_WARN_BYTES);
        assert_eq!(ok_check.status, CheckStatus::Ok);
    }

    #[test]
    fn paused_runs_check_warns_only_older_than_7_days() {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let runs = vec![
            json!({
                "run_id": "run-old",
                "status": "PAUSED",
                "manifest": {
                    "paused_at": "2026-12-10T12:00:00Z",
                    "lead": { "profile": "claude" }
                }
            }),
            json!({
                "run_id": "run-recent",
                "status": "PAUSED",
                "manifest": {
                    "paused_at": "2026-12-20T12:00:00Z",
                    "lead": { "profile": "codex" }
                }
            }),
            json!({
                "run_id": "run-ended",
                "status": "ENDED",
                "manifest": {
                    "paused_at": "2026-12-01T12:00:00Z",
                    "lead": { "profile": "agy" }
                }
            }),
        ];
        let mut out = Vec::new();
        check_paused_runs(Some(&runs), true, now, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].check, "runs.paused");
        assert_eq!(out[0].status, CheckStatus::Aviso);
        assert!(out[0].detail.contains("run-old"));
        assert!(out[0].detail.contains("12d"));
        assert!(out[0].detail.contains("octryx claude --resume run-old"));
        assert!(out[0].detail.contains("octryx end run-old"));
        assert!(!out[0].detail.contains("run-recent"));
        assert!(!out[0].detail.contains("run-ended"));

        let mut ok_out = Vec::new();
        check_paused_runs(Some(&runs[1..]), true, now, &mut ok_out);
        assert_eq!(ok_out[0].status, CheckStatus::Ok);
        assert!(ok_out[0].detail.contains("1 pausada(s) recente(s)"));
    }
}

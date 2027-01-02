//! Launcher `octryx <perfil>`: sobe o daemon (G8), spawna o lead e multiplexa com `Ctrl-]`.

use std::fs::OpenOptions;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
pub(crate) use octryx_client::list_runs;
use octryx_core::api::{
    ApprovalDecideParams, ApprovalListResult, ApprovalRequest, AttachFrame, METHOD_APPROVAL_DECIDE,
    METHOD_APPROVAL_LIST, METHOD_RUN_PAUSE, METHOD_RUN_RESUME, METHOD_SESSION_LIST,
    METHOD_SESSION_SPAWN, PauseReason, RunInfo, RunPauseParams, RunResumeParams, RunResumeResult,
    RunStatus, SessionAttachParams, SessionInfo, SessionListParams, SessionSandboxKind,
    SessionSpawnParams, SessionSpawnResult,
};
use octryx_core::{Event, OctryxConfig, RunId, SessionId, SessionRole};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::signal::unix::{SignalKind, signal};

use crate::attach::{load_prefix_byte, send_frame};
use crate::client::ControlClient;
use crate::prefix::{PrefixAction, PrefixMachine};
use crate::raw::RawGuard;
use crate::term;

/// Guarda o daemon até o launcher confirmar que ele ficou pronto. Se a chamada
/// falhar ou for cancelada, encerra o processo em vez de deixá-lo órfão.
struct PendingDaemon(Option<std::process::Child>);

impl PendingDaemon {
    fn detach(mut self) {
        // O processo agora é o daemon persistente, fora da responsabilidade do launcher.
        self.0.take();
    }
}

impl Drop for PendingDaemon {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Garante que `octryxd` responde no socket; se não, sobe em segundo plano (G8).
pub async fn ensure_daemon(data_dir: &Path) -> Result<()> {
    start_daemon(data_dir).await?;
    crate::runtime::post_update(data_dir).await;
    Ok(())
}
async fn start_daemon(data_dir: &Path) -> Result<()> {
    if ControlClient::connect(data_dir).await.is_ok() {
        return Ok(());
    }
    std::fs::create_dir_all(data_dir)
        .with_context(|| format!("falha ao criar data_dir '{}'", data_dir.display()))?;
    let log_path = data_dir.join("octryxd.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("falha ao abrir '{}'", log_path.display()))?;
    let octryxd = find_octryxd()?;
    let child = Command::new(&octryxd)
        .arg("--data-dir")
        .arg(data_dir)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()
        .with_context(|| format!("falha ao iniciar '{}'", octryxd.display()))?;
    let mut child = PendingDaemon(Some(child));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if ControlClient::connect(data_dir).await.is_ok() {
            child.detach();
            return Ok(());
        }
        if let Some(status) = child
            .0
            .as_mut()
            .expect("daemon child is pending")
            .try_wait()
            .context("falha ao consultar processo octryxd")?
        {
            bail!("octryxd encerrou antes de ficar pronto ({status})");
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "octryxd não respondeu em '{}'; veja {}",
                data_dir.display(),
                log_path.display()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) fn find_octryxd() -> Result<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name("octryxd");
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    Ok(PathBuf::from("octryxd"))
}

/// Workers vivos na ordem de criação, sem o lead.
#[must_use]
pub fn live_workers<'a>(lead_id: &SessionId, sessions: &'a [SessionInfo]) -> Vec<&'a SessionInfo> {
    let mut others: Vec<&SessionInfo> = sessions
        .iter()
        .filter(|s| !s.state.is_exited() && &s.session_id != lead_id)
        .collect();
    others.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.session_id.as_str().cmp(b.session_id.as_str()))
    });
    others
}

/// Slot `0` = lead; `1..=9` = workers vivos na ordem de criação.
#[must_use]
pub fn session_for_slot(
    lead_id: &SessionId,
    sessions: &[SessionInfo],
    slot: u8,
) -> Option<SessionId> {
    if slot == 0 {
        return Some(lead_id.clone());
    }
    live_workers(lead_id, sessions)
        .get(usize::from(slot) - 1)
        .map(|s| s.session_id.clone())
}

/// Overlay `Ctrl-] l`.
#[must_use]
pub fn render_session_overlay(
    lead_id: &SessionId,
    sessions: &[SessionInfo],
    current: &SessionId,
) -> String {
    session_overlay_with(
        " Octryx  (0=lead  1-9  l=lista  a=aprovar  e=eventos  t=take over  p=pausa  d=sair) ",
        lead_id,
        sessions,
        current,
    )
}

/// Rótulo curto do tipo de sandbox de sistema exibido na CLI e nos overlays.
#[must_use]
pub(crate) fn sandbox_kind_label(kind: SessionSandboxKind) -> &'static str {
    match kind {
        SessionSandboxKind::MacosSeatbelt => "macos-seatbelt",
        SessionSandboxKind::LinuxLandlock => "linux-landlock",
        SessionSandboxKind::Harness => "harness",
        SessionSandboxKind::None => "none",
    }
}

fn session_overlay_with(
    title: &str,
    lead_id: &SessionId,
    sessions: &[SessionInfo],
    current: &SessionId,
) -> String {
    let mut lines = vec![title.to_string()];
    let lead_info = sessions.iter().find(|s| &s.session_id == lead_id);
    let lead_state = lead_info
        .map(|s| s.state.to_string())
        .unwrap_or_else(|| "—".to_string());
    let lead_sandbox = lead_info
        .map(|s| sandbox_kind_label(s.sandbox.kind))
        .unwrap_or("—");
    let mark = if current == lead_id { '*' } else { ' ' };
    lines.push(format!(
        " {mark}0  {lead_id}  lead  {lead_state}  sandbox={lead_sandbox}"
    ));
    for (idx, info) in live_workers(lead_id, sessions).iter().take(9).enumerate() {
        let n = idx + 1;
        let mark = if current == &info.session_id {
            '*'
        } else {
            ' '
        };
        lines.push(format!(
            " {mark}{n}  {}  {}  {}  sandbox={}",
            info.session_id,
            info.profile,
            info.state,
            sandbox_kind_label(info.sandbox.kind)
        ));
    }
    paint_overlay(&lines)
}

fn paint_overlay(lines: &[String]) -> String {
    let mut out = String::from("\x1b[H");
    for line in lines {
        out.push_str(line);
        out.push_str("\x1b[K\r\n");
    }
    out
}

/// Overlay `Ctrl-] a`.
#[must_use]
pub fn render_approval_overlay(pending: Option<&ApprovalRequest>) -> String {
    let mut lines = vec![" Octryx  aprovação  (y=aprova  n=nega  outra tecla=volta) ".to_string()];
    match pending {
        None => lines.push(" nenhum pedido pendente".to_string()),
        Some(req) => {
            let task = req
                .task_id
                .as_ref()
                .map_or_else(|| "-".to_string(), ToString::to_string);
            let rule = req.rule.as_deref().unwrap_or("-");
            let workdir = if req.workdir.is_empty() {
                "-"
            } else {
                req.workdir.as_str()
            };
            let command = if req.command.is_empty() {
                req.summary.as_str()
            } else {
                req.command.as_str()
            };
            lines.push(format!(" pedido  {}", req.approval_id));
            let role = match req.role {
                SessionRole::Lead => "lead",
                SessionRole::Worker => "worker",
                SessionRole::Reviewer => "reviewer",
            };
            lines.push(format!(" sessão  {}  {role}  task={task}", req.session_id));
            lines.push(format!(" ferramenta  {}  regra={rule}", req.tool));
            lines.push(format!(" pasta   {workdir}"));
            if req.waiting_decision {
                lines.push(" status  agente esperando decisão".to_string());
            }
            lines.push(format!(" comando {command}"));
            if !req.targets.is_empty() {
                lines.push(format!(" alvos   {}", req.targets.join(", ")));
            }
            if req.command_truncated {
                lines.push(" AVISO   comando cortado (>16 KiB); só pode ser negado".to_string());
            }
            lines.push(format!(" pedido em  {}", req.requested_at.to_rfc3339()));
            lines.push(format!(" expira  {}", req.expires_at.to_rfc3339()));
            if req.command_truncated {
                lines.push(" negar? [n]".to_string());
            } else {
                lines.push(" aprovar? [y/n]".to_string());
            }
        }
    }
    paint_overlay(&lines)
}

/// Overlay `Ctrl-] e`: últimos 30 eventos.
#[must_use]
pub fn render_events_overlay(events: &[Event]) -> String {
    let mut lines = vec![" Octryx  eventos  (qualquer tecla volta) ".to_string()];
    let start = events.len().saturating_sub(30);
    let shown = &events[start..];
    if shown.is_empty() {
        lines.push(" nenhum evento".to_string());
    } else {
        for ev in shown {
            lines.push(format!(
                " {}  {}  {}",
                ev.ts.to_rfc3339(),
                ev.event_type,
                ev.subject
            ));
        }
    }
    paint_overlay(&lines)
}

/// Overlay `Ctrl-] t`.
#[must_use]
pub fn render_takeover_overlay(
    lead_id: &SessionId,
    sessions: &[SessionInfo],
    current: &SessionId,
) -> String {
    session_overlay_with(
        " Octryx  take over  (número=sessão  t=volta ao lead) ",
        lead_id,
        sessions,
        current,
    )
}

pub(crate) fn load_workdir_config(workdir: &Path) -> Result<OctryxConfig> {
    OctryxConfig::load_project(workdir).map_err(anyhow::Error::msg)
}

pub(crate) fn require_known_profile(profile: &str, workdir: &Path) -> Result<()> {
    let config = load_workdir_config(workdir)?;
    if config.agents.contains_key(profile) {
        return Ok(());
    }
    let mut names: Vec<&str> = config.agents.keys().map(String::as_str).collect();
    names.sort_unstable();
    bail!(
        "perfil desconhecido '{profile}'; use um perfil de octryx.toml (disponíveis: {})",
        names.join(", ")
    );
}

/// Compara workdirs pela forma canônica quando existir.
#[must_use]
pub(crate) fn same_workdir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
}

/// `--help`/`-h` entre os args do perfil, antes de um eventual `--`.
#[must_use]
pub(crate) fn wants_launcher_help(extra_args: &[String]) -> bool {
    extra_args
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "--help" || a == "-h")
}

/// Texto da ajuda do launcher (`octryx <perfil> --help`).
#[must_use]
pub(crate) fn launcher_help(profile: &str) -> String {
    let login = if profile == "claude" {
        "  --renew-login                   com --resume, renova o login no Claude direto antes da retomada\n"
    } else {
        ""
    };
    format!(
        "Abre um lead com o perfil `{profile}` e anexa o terminal.\n\
\n\
Uso: octryx [--no-sandbox] {profile} [--resume [run]] [--no-sandbox] [-- args do harness…]\n\
\n\
Opções do launcher:\n\
  --resume [id], --resume=<id>    retoma um run pausado, pelo id do run ou da conversa\n\
                                  do cliente (sem id, o mais recente desta pasta)\n\
{login}  --no-sandbox                    abre o lead sem o sandbox do sistema\n\
  -h, --help                      mostra esta ajuda e sai\n\
\n\
Argumentos que o launcher não conhece são repassados ao harness. Para repassar\n\
algo que colida com as opções acima, ponha depois de `--`:\n\
  octryx {profile} -- --model opus\n\
\n\
Para ver a ajuda do próprio harness:\n\
  octryx {profile} -- --help\n"
    )
}

/// Extrai `--resume` / `--resume=<id>` e `--no-sandbox` dos args extras do launcher.
/// Após `--`, tudo é repassado sem interpretar.
#[must_use]
pub(crate) fn take_launcher_flags(args: Vec<String>) -> (bool, Option<String>, bool, Vec<String>) {
    let mut resume = false;
    let mut run_id = None;
    let mut no_sandbox = false;
    let mut rest = Vec::new();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            rest.push(arg);
            rest.extend(iter);
            break;
        }
        if arg == "--no-sandbox" {
            no_sandbox = true;
        } else if let Some(id) = arg.strip_prefix("--resume=") {
            resume = true;
            if !id.is_empty() {
                run_id = Some(id.to_string());
            }
        } else if arg == "--resume" {
            resume = true;
            if let Some(next) = iter.next() {
                if next == "--" {
                    rest.push(next);
                    rest.extend(iter);
                    break;
                } else if next.starts_with('-') {
                    if next == "--no-sandbox" {
                        no_sandbox = true;
                    } else {
                        rest.push(next);
                    }
                } else {
                    run_id = Some(next);
                }
            }
        } else {
            rest.push(arg);
        }
    }
    (resume, run_id, no_sandbox, rest)
}

/// Extrai `--resume` / `--resume=<id>` dos args extras do launcher.
#[cfg(test)]
#[must_use]
pub(crate) fn take_resume_flag(args: Vec<String>) -> (bool, Option<String>, Vec<String>) {
    let (resume, run_id, _, rest) = take_launcher_flags(args);
    (resume, run_id, rest)
}

fn validate_resume_id(profile: &str, id: &str) -> Result<RunId> {
    if !id.starts_with("run-") {
        let hint = if profile == "claude" {
            format!(" (ex.: `claude --resume {id}`)")
        } else {
            String::new()
        };
        bail!(
            "'{id}' não é id de run do Octryx (run-…). Veja `octryx runs`; para retomar só a conversa do harness use o próprio harness{hint}"
        );
    }
    RunId::new(id.to_string()).with_context(|| format!("id de run inválido: {id}"))
}

/// Separa o ID de conversa do cliente (`--conversation`, `-r` ou `resume`) dos outros argumentos.
/// O que vem depois de `--` não é interpretado.
fn take_conversation(args: &[String]) -> Option<(String, Vec<String>)> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    for (i, arg) in args[..end].iter().enumerate() {
        let (id, used) = if let Some(id) = arg.strip_prefix("--conversation=") {
            (id, 1)
        } else if matches!(arg.as_str(), "--conversation" | "-r" | "resume") && i + 1 < end {
            (args[i + 1].as_str(), 2)
        } else {
            continue;
        };
        let mut rest = args.to_vec();
        rest.drain(i..i + used);
        return Some((id.to_string(), rest));
    }
    None
}

/// Run não encerrada desta pasta cujo lead é dono da conversa. Uma run viva vem antes das
/// pausadas, para a mesma conversa não abrir duas vezes. Entre pausadas, vale a mais recente.
async fn run_for_conversation(
    control: &mut ControlClient,
    cwd: &Path,
    conversation: &str,
) -> Result<Option<RunId>> {
    let sessions = list_sessions(control).await?;
    Ok(list_runs(control)
        .await?
        .into_iter()
        .filter(|r| {
            same_workdir(&r.workdir, cwd)
                && !matches!(r.status, RunStatus::Ending | RunStatus::Ended)
        })
        .filter(|r| {
            let saved = r.manifest.as_ref().map(|m| &m.lead.native_session_id);
            let live = sessions
                .iter()
                .find(|s| s.session_id == r.lead_session_id)
                .map(|s| &s.native_session_id);
            [saved, live]
                .into_iter()
                .flatten()
                .any(|id| id.as_deref() == Some(conversation))
        })
        .max_by_key(|r| (r.status != RunStatus::Paused, paused_at(r)))
        .map(|r| r.run_id))
}

fn paused_at(run: &RunInfo) -> Option<chrono::DateTime<chrono::Utc>> {
    run.manifest.as_ref().map(|m| m.paused_at)
}

/// Sem id: a pausada mais recente deste diretório; empate de `paused_at` é ambíguo.
pub(crate) fn pick_latest_paused(runs: &[RunInfo], cwd: &Path) -> Result<RunId> {
    if let Some(changing) = runs.iter().find(|r| {
        same_workdir(&r.workdir, cwd)
            && matches!(
                r.status,
                RunStatus::Pausing | RunStatus::Resuming | RunStatus::Active
            )
    }) {
        bail!(
            "run {} em {} neste projeto. Use octryx continue {} ou indique explicitamente o ID da run pausada",
            changing.run_id,
            crate::run_status_label(changing.status),
            changing.run_id
        );
    }
    let mut paused: Vec<&RunInfo> = runs
        .iter()
        .filter(|run| run.status == RunStatus::Paused && same_workdir(&run.workdir, cwd))
        .collect();
    if paused.is_empty() {
        bail!("nenhuma run pausada neste diretório; informe o id: octryx <perfil> --resume <run>");
    }
    paused.sort_by(|a, b| {
        paused_at(b)
            .cmp(&paused_at(a))
            .then_with(|| a.run_id.as_str().cmp(b.run_id.as_str()))
    });
    let newest = paused_at(paused[0]);
    let tied: Vec<&RunInfo> = paused
        .iter()
        .copied()
        .filter(|run| paused_at(run) == newest)
        .collect();
    if tied.len() > 1 {
        let mut lines = vec!["várias runs pausadas neste diretório; informe o id:".to_string()];
        for run in &paused {
            let when = paused_at(run)
                .map(|ts| ts.to_rfc3339())
                .unwrap_or_else(|| "-".to_string());
            lines.push(format!("  {}  pausada em {when}", run.run_id));
        }
        bail!("{}", lines.join("\n"));
    }
    Ok(tied[0].run_id.clone())
}

/// Uma única run no diretório com o estado pedido; várias → pede o id.
pub(crate) fn pick_single_status(runs: &[RunInfo], cwd: &Path, status: RunStatus) -> Result<RunId> {
    let matched: Vec<&RunInfo> = runs
        .iter()
        .filter(|run| run.status == status && same_workdir(&run.workdir, cwd))
        .collect();
    match matched.as_slice() {
        [] => bail!("nenhuma run {status:?} neste diretório; informe o id"),
        [one] => Ok(one.run_id.clone()),
        many => {
            let ids = many
                .iter()
                .map(|run| run.run_id.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            bail!("várias runs neste diretório ({ids}); informe o id");
        }
    }
}

pub(crate) fn run_id_for_lead(lead: &SessionId) -> Result<RunId> {
    RunId::new(format!("run-{lead}"))
        .with_context(|| format!("run_id inválido na convenção run-{lead}"))
}

fn take_login_flag(args: &mut Vec<String>) -> bool {
    if let Some(index) = args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .position(|arg| arg == "--renew-login")
    {
        args.remove(index);
        return true;
    }
    false
}

fn renew_claude_login(binary: &Path) -> Result<()> {
    // Apenas autenticação. Nenhuma mensagem, arquivo de projeto ou configuração
    // de agente é passada ao cliente fora do sandbox.
    let dir = tempfile::tempdir()?;
    let auth = |verb: &str| {
        let mut cmd = Command::new(binary);
        cmd.current_dir(dir.path()).args(["auth", verb]);
        cmd
    };
    if !auth("login")
        .status()
        .context("falha ao iniciar claude auth login")?
        .success()
    {
        bail!("login interrompido. A retomada não foi iniciada");
    }
    let status = auth("status").arg("--json").output()?;
    if !status.status.success()
        || !serde_json::from_slice::<serde_json::Value>(&status.stdout)
            .is_ok_and(|v| v["loggedIn"] == true)
    {
        bail!("login do Claude não confirmado. A retomada não foi iniciada");
    }
    Ok(())
}

/// Só uma ação do teclado do operador chama este fluxo. O login usa o TTY
/// local em modo normal. Nenhum dado do PTY remoto vira entrada do comando.
pub(crate) fn renew_from_terminal(adapter: &str, guard: &mut RawGuard) {
    use std::io::IsTerminal;
    if adapter != "claude-code"
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
        || std::env::var_os(octryx_core::api::SESSION_TOKEN_ENV).is_some()
    {
        eprintln!("\r\nRenovação disponível no terminal humano de uma sessão Claude.\r");
        return;
    }
    guard.restore();
    eprintln!(
        "Octryx — digite renovar e Enter para abrir claude auth login fora do projeto. Enter cancela."
    );
    let mut answer = String::new();
    let confirmed = std::io::stdin().read_line(&mut answer).is_ok() && answer.trim() == "renovar";
    let message = if !confirmed {
        "Login cancelado. Sessão preservada."
    } else if renew_claude_login(Path::new("claude")).is_ok() {
        "Login confirmado. Reenvie sua mensagem ao Claude."
    } else {
        "O login não foi confirmado. A sessão continua aberta."
    };
    *guard = RawGuard::enter();
    eprintln!("\r\nOctryx — {message}\r");
}

async fn await_checkpoint(control: &mut ControlClient, id: &RunId) -> Result<()> {
    let start = tokio::time::Instant::now();
    let mut next_notice = Duration::ZERO;
    loop {
        let state = control
            .call(
                octryx_core::api::METHOD_RUN_GET,
                serde_json::json!({"run_id":id}),
            )
            .await?;
        let status: RunStatus = serde_json::from_value(state["status"].clone())?;
        match status {
            RunStatus::Paused => return Ok(()),
            RunStatus::Pausing => {
                let elapsed = start.elapsed();
                if elapsed >= next_notice {
                    if let Ok(progress) = control
                        .call("run.progress", serde_json::json!({"run_id":id}))
                        .await
                        && let Some(stage) = progress["stage"].as_str()
                    {
                        eprintln!("Etapa atual: {stage}");
                    }
                    eprintln!(
                        "Run {id} em PAUSING há pelo menos {} s. Aguardando checkpoint. Ctrl-C cancela apenas esta espera.",
                        elapsed.as_secs()
                    );
                    next_notice = elapsed + Duration::from_secs(15);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            RunStatus::Active => bail!(
                "run {id} já está ACTIVE. Use octryx attach --run {id}. Para trocar de lead, use octryx pause {id} e aguarde PAUSED"
            ),
            RunStatus::Resuming => {
                bail!("run {id} em RESUMING. Aguarde ACTIVE e use octryx attach --run {id}")
            }
            _ => bail!("run {id} encerrada ou em encerramento"),
        }
    }
}

/// `octryx <perfil> [args…]`: spawn lead + attach multiplexado.
pub async fn run(
    data_dir: Option<PathBuf>,
    args: Vec<String>,
    no_sandbox_flag: bool,
) -> Result<()> {
    let Some((profile, extra_args)) = args.split_first() else {
        bail!("informe um perfil (ex.: octryx claude)");
    };
    let mut extra_args = extra_args.to_vec();
    if wants_launcher_help(&extra_args) {
        print!("{}", launcher_help(profile));
        return Ok(());
    }
    let renew = profile == "claude" && take_login_flag(&mut extra_args);
    let (resume, resume_run, no_sandbox_arg, extra_args) = take_launcher_flags(extra_args);
    let no_sandbox = no_sandbox_flag || no_sandbox_arg;
    if renew {
        use std::io::IsTerminal;
        if !resume
            || no_sandbox
            || !extra_args.is_empty()
            || std::env::var_os(octryx_core::api::SESSION_TOKEN_ENV).is_some()
            || !std::io::stdin().is_terminal()
        {
            bail!(
                "use octryx claude --renew-login --resume ID_DA_RUN em um terminal humano, mantendo o sandbox"
            );
        }
    }
    // `--resume ID` aceita a run ou a conversa do cliente.
    let (conversation, lead_args) = match &resume_run {
        Some(id) if !renew && !id.starts_with("run-") => (Some(id.clone()), extra_args.clone()),
        None if !resume => match take_conversation(&extra_args) {
            Some((id, rest)) => (Some(id), rest),
            None => (None, extra_args.clone()),
        },
        _ => (None, extra_args.clone()),
    };
    let workdir = std::env::current_dir().context("falha ao obter diretório atual")?;
    let workspace =
        octryx_core::workspace::Workspace::configured(&workdir).map_err(anyhow::Error::msg)?;
    if let Some(ws) = &workspace {
        ws.current().map_err(anyhow::Error::msg)?;
    }
    require_known_profile(profile, &workdir)?;
    if !renew {
        crate::runtime::warn_auth(profile).await;
    }
    let data_dir = crate::client::resolve_data_dir(data_dir)?;
    ensure_daemon(&data_dir).await?;

    let mut control = ControlClient::connect(&data_dir).await?;
    let (cols, rows) = term::size();
    let found = match &conversation {
        Some(id) => run_for_conversation(&mut control, &workdir, id).await?,
        None => None,
    };
    if let Some(run_id) = &found {
        eprintln!(
            "Esta conversa pertence à run {run_id}. Retomando a mesma run, com as tasks dela."
        );
    }
    let resume_run = match &found {
        Some(id) => Some(id.clone()),
        None => resume_run
            .map(|id| validate_resume_id(profile, &id))
            .transpose()?,
    };
    if resume || found.is_some() {
        let run_id = match resume_run {
            Some(id) => {
                if workspace.is_some()
                    && !list_runs(&mut control)
                        .await?
                        .iter()
                        .any(|r| r.run_id == id && same_workdir(&r.workdir, &workdir))
                {
                    bail!("execução fora do projeto selecionado");
                }
                id
            }
            None => {
                let runs = list_runs(&mut control).await?;
                pick_latest_paused(&runs, &workdir)?
            }
        };
        tokio::time::timeout(
            Duration::from_secs(180),
            await_checkpoint(&mut control, &run_id),
        )
        .await
        .context(
            "checkpoint ainda indisponível. Confira octryx runs antes de repetir a retomada",
        )??;
        if renew {
            renew_claude_login(Path::new("claude"))?;
        }
        let params = RunResumeParams {
            expected_paused_at: None,
            lead_args,
            run_id,
            // A conversa só volta com o perfil gravado na run.
            lead_profile: found.is_none().then(|| profile.to_string()),
            env: std::env::vars().collect(),
            cols,
            rows,
            no_sandbox: Some(no_sandbox),
        };
        let resumed: RunResumeResult = serde_json::from_value(
            crate::runtime::transition(
                &data_dir,
                &mut control,
                &params.run_id,
                METHOD_RUN_RESUME,
                serde_json::to_value(&params)?,
            )
            .await?,
        )
        .context("resposta de run.resume inválida")?;
        if no_sandbox {
            eprintln!("aviso: retomando o lead sem o sandbox do Octryx (--no-sandbox)");
        }
        for note in &resumed.divergences {
            eprintln!("divergência: {note}");
        }
        mux(
            &data_dir,
            &mut control,
            resumed.lead_session_id,
            resumed.run_id,
            &continue_options(
                found.is_none().then_some(profile.as_str()),
                &params.lead_args,
            ),
        )
        .await
    } else {
        if no_sandbox {
            eprintln!("aviso: abrindo o lead sem o sandbox do Octryx (--no-sandbox)");
        }
        let params = SessionSpawnParams {
            profile: profile.to_string(),
            role: SessionRole::Lead,
            workdir,
            session_id: None,
            task_id: None,
            extra_args,
            env: std::env::vars().collect(),
            cols,
            rows,
            managed_worktree: false,
            no_sandbox,
        };
        let spawned: SessionSpawnResult = serde_json::from_value(
            control
                .call(METHOD_SESSION_SPAWN, serde_json::to_value(&params)?)
                .await?,
        )
        .context("resposta de session.spawn inválida")?;
        for warning in &spawned.warnings {
            eprintln!("aviso: {warning}");
        }
        let run_id = run_id_for_lead(&spawned.session_id)?;
        let options = continue_options(Some(profile), &params.extra_args);
        mux(
            &data_dir,
            &mut control,
            spawned.session_id,
            run_id,
            &options,
        )
        .await
    }
}

/// Opções para repetir em `octryx continue`. Só as de permissão: um pedido inicial não pode
/// ser enviado de novo.
pub(crate) fn continue_options(profile: Option<&str>, args: &[String]) -> String {
    let flags: Vec<&str> = args
        .iter()
        .take_while(|a| a.as_str() != "--")
        .map(String::as_str)
        .filter(|a| matches!(*a, "--yolo" | "--dangerously-skip-permissions"))
        .collect();
    match profile {
        Some(profile) if !flags.is_empty() => format!(" --with {profile} {}", flags.join(" ")),
        _ => String::new(),
    }
}

/// Depois que o lead sai, mostra como voltar para a mesma run. Silencioso se ela foi encerrada.
async fn print_continue(control: &mut ControlClient, run_id: &RunId, options: &str) {
    let Ok(run) = control
        .call(
            octryx_core::api::METHOD_RUN_GET,
            serde_json::json!({"run_id":run_id}),
        )
        .await
    else {
        return;
    };
    if serde_json::from_value::<RunStatus>(run["status"].clone())
        .is_ok_and(|s| !matches!(s, RunStatus::Ending | RunStatus::Ended))
    {
        eprintln!(
            "Para voltar a esta run, com as tasks dela:\n  octryx continue {run_id}{options}"
        );
    }
}

pub(crate) async fn mux(
    data_dir: &Path,
    control: &mut ControlClient,
    lead_id: SessionId,
    run_id: RunId,
    options: &str,
) -> Result<()> {
    let mut current = lead_id.clone();
    let mut prefix = PrefixMachine::new(load_prefix_byte());
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut sigwinch = signal(SignalKind::window_change()).context("SIGWINCH")?;
    let mut sigterm = signal(SignalKind::terminate()).context("SIGTERM")?;
    let mut sigint = signal(SignalKind::interrupt()).context("SIGINT")?;
    let mut guard = RawGuard::enter();

    loop {
        let attach_client = ControlClient::connect(data_dir).await?;
        let (cols, rows) = term::size();
        let (info, mut conn) = attach_client
            .session_attach(SessionAttachParams {
                session_id: current.clone(),
                cols,
                rows,
            })
            .await?;
        send_frame(&mut conn.writer, &AttachFrame::Resize { cols, rows }).await?;
        send_frame(&mut conn.writer, &AttachFrame::Focus).await?;

        let mut sock_buf = Vec::new();
        let mut in_buf = [0u8; 1024];
        let mut sock_read = [0u8; 8192];
        let mut overlay = false;
        let mut pending_approval: Option<String> = None;
        let mut switch_to: Option<SessionId> = None;
        let mut end: Option<MuxEnd> = None;

        loop {
            tokio::select! {
                n = conn.reader.read(&mut sock_read) => {
                    let n = n.context("leitura do attach")?;
                    if n == 0 {
                        if current == lead_id {
                            end = Some(MuxEnd::LeadExited(None));
                        } else {
                            switch_to = Some(lead_id.clone());
                        }
                        break;
                    }
                    sock_buf.extend_from_slice(&sock_read[..n]);
                    loop {
                        match AttachFrame::decode(&sock_buf) {
                            Ok(None) => break,
                            Ok(Some((frame, used))) => {
                                sock_buf.drain(..used);
                                match frame {
                                    AttachFrame::Data(bytes) if !overlay => {
                                        stdout.write_all(&bytes).await?;
                                        stdout.flush().await?;
                                    }
                                    AttachFrame::Data(_) | AttachFrame::State(_)
                                    | AttachFrame::Resize { .. }
                                    | AttachFrame::Focus
                                    | AttachFrame::Detach => {}
                                    AttachFrame::Exit(code) => {
                                        if current == lead_id {
                                            end = Some(MuxEnd::LeadExited(code));
                                        } else {
                                            switch_to = Some(lead_id.clone());
                                        }
                                    }
                                }
                            }
                            Err(err) => bail!("frame de attach inválido: {err}"),
                        }
                    }
                    if end.is_some() || switch_to.is_some() {
                        break;
                    }
                }
                n = stdin.read(&mut in_buf) => {
                    let n = n.context("leitura do teclado")?;
                    if n == 0 {
                        send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                        end = Some(MuxEnd::Detached);
                        break;
                    }
                    let mut stop = false;
                    for action in prefix.handle_bytes(&in_buf[..n]) {
                        match action {
                            PrefixAction::Forward(bytes) if !bytes.is_empty() && !overlay => {
                                send_frame(&mut conn.writer, &AttachFrame::Data(bytes)).await?;
                            }
                            PrefixAction::RenewClaude=>{
                                stdout.flush().await?;
                                renew_from_terminal(info["adapter"].as_str().unwrap_or_default(),&mut guard);
                                send_frame(&mut conn.writer,&AttachFrame::Focus).await?;
                                break;
                            }
                            PrefixAction::Detach => {
                                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                end = Some(MuxEnd::Detached);
                                stop = true;
                                break;
                            }
                            PrefixAction::SwitchLead => {
                                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                switch_to = Some(lead_id.clone());
                                stop = true;
                                break;
                            }
                            PrefixAction::SwitchSlot(slot) => {
                                let list = list_sessions(control).await?;
                                if let Some(id) = session_for_slot(&lead_id, &list, slot) {
                                    send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                    switch_to = Some(id);
                                    stop = true;
                                    break;
                                }
                            }
                            PrefixAction::ShowList => {
                                overlay = true;
                                let list = list_sessions(control).await.unwrap_or_default();
                                stdout
                                    .write_all(render_session_overlay(&lead_id, &list, &current).as_bytes())
                                    .await?;
                                stdout.flush().await?;
                            }
                            PrefixAction::HideOverlay => {
                                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                switch_to = Some(current.clone());
                                stop = true;
                                break;
                            }
                            PrefixAction::PauseRun => {
                                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                let params = RunPauseParams {
                                    run_id: Some(run_id.clone()),
                                    token: None,
                                    reason: PauseReason::UserPause,
                                };
                                control
                                    .call(METHOD_RUN_PAUSE, serde_json::to_value(&params)?)
                                    .await?;
                                end = Some(MuxEnd::Paused);
                                stop = true;
                                break;
                            }
                            PrefixAction::ShowApproval => {
                                overlay = true;
                                let pending = list_approvals(control).await.unwrap_or_default();
                                pending_approval =
                                    pending.first().map(|req| req.approval_id.clone());
                                stdout
                                    .write_all(
                                        render_approval_overlay(pending.first()).as_bytes(),
                                    )
                                    .await?;
                                stdout.flush().await?;
                            }
                            PrefixAction::DecideApproval(approve) => {
                                if let Some(id) = pending_approval.take() {
                                    let params = ApprovalDecideParams {
                                        expected_late: None,
                                        approval_id: id,
                                        approve,
                                        note: None,
                                    };
                                    let _ = control
                                        .call(
                                            METHOD_APPROVAL_DECIDE,
                                            serde_json::to_value(&params)?,
                                        )
                                        .await;
                                }
                                send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                switch_to = Some(current.clone());
                                stop = true;
                                break;
                            }
                            PrefixAction::ShowEvents => {
                                overlay = true;
                                let events =
                                    list_run_events(control, &run_id).await.unwrap_or_default();
                                stdout
                                    .write_all(render_events_overlay(&events).as_bytes())
                                    .await?;
                                stdout.flush().await?;
                            }
                            PrefixAction::ShowTakeover => {
                                if current != lead_id {
                                    prefix.reset();
                                    send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                                    switch_to = Some(lead_id.clone());
                                    stop = true;
                                    break;
                                }
                                overlay = true;
                                let list = list_sessions(control).await.unwrap_or_default();
                                stdout
                                    .write_all(
                                        render_takeover_overlay(&lead_id, &list, &current)
                                            .as_bytes(),
                                    )
                                    .await?;
                                stdout.flush().await?;
                            }
                            PrefixAction::Forward(_) => {}
                        }
                    }
                    if stop {
                        break;
                    }
                }
                _ = sigwinch.recv() => {
                    let (cols, rows) = term::size();
                    send_frame(&mut conn.writer, &AttachFrame::Resize { cols, rows }).await?;
                }
                _ = sigterm.recv() => {
                    send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                    end = Some(MuxEnd::Detached);
                    break;
                }
                _ = sigint.recv() => {
                    send_frame(&mut conn.writer, &AttachFrame::Detach).await.ok();
                    end = Some(MuxEnd::Detached);
                    break;
                }
            }
        }

        drop(conn);
        if let Some(end) = end {
            let _ = stdout.flush().await;
            guard.restore();
            match end {
                MuxEnd::Detached => return Ok(()),
                MuxEnd::Paused => {
                    writeln_paused(&run_id)?;
                    print_continue(control, &run_id, options).await;
                    return Ok(());
                }
                MuxEnd::LeadExited(code) => {
                    writeln_exit(&lead_id, code)?;
                    print_continue(control, &run_id, options).await;
                    // A leitura pendente do teclado prenderia o processo até a próxima tecla.
                    std::process::exit(code.unwrap_or(0));
                }
            }
        }
        if let Some(id) = switch_to {
            current = id;
        }
    }
}

enum MuxEnd {
    Detached,
    Paused,
    LeadExited(Option<i32>),
}

pub(crate) async fn list_sessions(control: &mut ControlClient) -> Result<Vec<SessionInfo>> {
    let res = control
        .call(
            METHOD_SESSION_LIST,
            serde_json::to_value(&SessionListParams {
                include_exited: false,
            })?,
        )
        .await?;
    serde_json::from_value(res).context("resposta de session.list inválida")
}

async fn list_approvals(control: &mut ControlClient) -> Result<Vec<ApprovalRequest>> {
    let res = control
        .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
        .await?;
    let listed: ApprovalListResult =
        serde_json::from_value(res).context("resposta de approval.list inválida")?;
    Ok(listed.pending)
}

async fn list_run_events(control: &mut ControlClient, run_id: &RunId) -> Result<Vec<Event>> {
    let res = control
        .call(
            "events.list",
            serde_json::json!({
                "filter": ">",
                "from_seq": serde_json::Value::Null,
                "limit": 200,
            }),
        )
        .await?;
    let events: Vec<Event> =
        serde_json::from_value(res).context("resposta de events.list inválida")?;
    let for_run: Vec<Event> = events
        .iter()
        .filter(|ev| ev.run_id.as_ref() == Some(run_id))
        .cloned()
        .collect();
    let chosen = if for_run.is_empty() { events } else { for_run };
    let start = chosen.len().saturating_sub(30);
    Ok(chosen[start..].to_vec())
}

fn writeln_exit(id: &SessionId, code: Option<i32>) -> Result<()> {
    use std::io::Write;
    match code {
        Some(code) => writeln!(std::io::stderr(), "sessão {id} encerrada (código {code})")?,
        None => writeln!(std::io::stderr(), "sessão {id} encerrada")?,
    }
    Ok(())
}

fn writeln_paused(id: &RunId) -> Result<()> {
    use std::io::Write;
    writeln!(std::io::stderr(), "run {id} pausada")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    use octryx_core::{SessionRole, SessionState};

    fn sid(id: &str) -> SessionId {
        SessionId::new(id).unwrap()
    }

    #[tokio::test]
    async fn pending_daemon_is_killed_and_reaped_when_guard_drops() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let child = Command::new("/bin/cat")
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("start fake daemon waiting for input");
            let pid = Pid::from_raw(child.id() as i32);
            drop(PendingDaemon(Some(child)));
            assert_eq!(kill(pid, None).unwrap_err(), Errno::ESRCH);
        })
        .await
        .expect("daemon guard test timed out");
    }

    fn sess(
        id: &str,
        profile: &str,
        started_sec: u32,
        state: SessionState,
        role: SessionRole,
    ) -> SessionInfo {
        SessionInfo {
            function: None,
            permissions: vec![],
            session_id: sid(id),
            profile: profile.to_string(),
            adapter: "pty-generic".to_string(),
            role,
            state,
            pid: Some(1),
            workdir: PathBuf::from("/tmp"),
            task_id: None,
            native_session_id: None,
            started_at: Utc
                .timestamp_opt(1_700_000_000 + i64::from(started_sec), 0)
                .unwrap(),
            ended_at: None,
            end_reason: None,
            warning: None,
            sandbox: Default::default(),
            attached_clients: 0,
        }
    }

    #[test]
    fn numbering_skips_lead_and_exited_and_orders_by_creation() {
        let lead = sid("sess-lead");
        let sessions = vec![
            sess(
                "sess-lead",
                "claude",
                0,
                SessionState::Idle,
                SessionRole::Lead,
            ),
            sess(
                "sess-late",
                "codex",
                20,
                SessionState::Busy,
                SessionRole::Worker,
            ),
            sess(
                "sess-dead",
                "agy",
                5,
                SessionState::Exited { code: Some(1) },
                SessionRole::Worker,
            ),
            sess(
                "sess-early",
                "agy",
                10,
                SessionState::Idle,
                SessionRole::Worker,
            ),
        ];
        assert_eq!(
            session_for_slot(&lead, &sessions, 0).unwrap().as_str(),
            "sess-lead"
        );
        assert_eq!(
            session_for_slot(&lead, &sessions, 1).unwrap().as_str(),
            "sess-early"
        );
        assert_eq!(
            session_for_slot(&lead, &sessions, 2).unwrap().as_str(),
            "sess-late"
        );
        assert!(session_for_slot(&lead, &sessions, 3).is_none());
        let overlay = render_session_overlay(&lead, &sessions, &sid("sess-early"));
        assert!(overlay.contains("sess-lead"));
        assert!(overlay.contains("sess-early"));
        assert!(overlay.contains("sess-late"));
        assert!(!overlay.contains("sess-dead"));
        assert!(overlay.contains("*1"));
    }

    fn paused_run(id: &str, workdir: &Path, paused_at: &str) -> RunInfo {
        serde_json::from_value(serde_json::json!({
            "run_id": id,
            "status": "PAUSED",
            "lead_session_id": "sess-lead",
            "workdir": workdir,
            "sessions": [],
            "manifest": {
                "run_id": id,
                "paused_at": paused_at,
                "reason": "user_pause",
                "clean": true,
                "lead": {
                    "session_id": "sess-lead",
                    "profile": "claude",
                    "role": "lead",
                    "task_id": null,
                    "round": null,
                    "workdir": workdir,
                    "checkpoint_ref": null,
                    "native_session_id": null,
                    "handoff": null,
                    "last_state": {"state": "idle"}
                },
                "sessions": [],
                "pending_inbox": {},
                "elapsed_minutes": {}
            }
        }))
        .unwrap()
    }

    #[test]
    fn renewal_is_explicit_and_stops_on_failed_auth() {
        use std::os::unix::fs::PermissionsExt;
        let mut args = vec![
            "--resume".into(),
            "--renew-login".into(),
            "id".into(),
            "--".into(),
            "--renew-login".into(),
        ];
        assert!(take_login_flag(&mut args));
        assert!(!take_login_flag(&mut args));
        assert_eq!(args, ["--resume", "id", "--", "--renew-login"]);
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("claude");
        for (login, valid, ok) in [(1, true, false), (0, false, false), (0, true, true)] {
            std::fs::write(
                &script,
                format!(
                    r#"#!/bin/sh
case "$*" in
  "auth login") exit {login} ;;
  "auth status --json") echo '{{"loggedIn":{valid}}}' ;;
  *) exit 2 ;;
esac
"#
                ),
            )
            .unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(renew_claude_login(&script).is_ok(), ok);
        }
    }

    #[test]
    fn help_do_launcher_so_antes_de_double_dash() {
        let v = |xs: &[&str]| xs.iter().map(|x| (*x).to_string()).collect::<Vec<_>>();
        assert!(wants_launcher_help(&v(&["--help"])));
        assert!(wants_launcher_help(&v(&["--resume", "-h"])));
        assert!(wants_launcher_help(&v(&[
            "--model", "x", "--help", "--", "a"
        ])));
        assert!(!wants_launcher_help(&v(&["--", "--help"])));
        assert!(!wants_launcher_help(&v(&["--resume", "--", "-h"])));
        assert!(!wants_launcher_help(&v(&["--model", "opus"])));
        assert!(launcher_help("claude").contains("octryx claude -- --help"));
    }

    #[test]
    fn take_resume_flag_parses_bare_equals_and_value() {
        let (on, id, rest) = take_resume_flag(vec!["--resume".into()]);
        assert!(on);
        assert!(id.is_none());
        assert!(rest.is_empty());

        let (on, id, rest) =
            take_resume_flag(vec!["--resume".into(), "run-abc".into(), "--foo".into()]);
        assert!(on);
        assert_eq!(id.as_deref(), Some("run-abc"));
        assert_eq!(rest, vec!["--foo"]);

        let (on, id, rest) = take_resume_flag(vec!["--resume=run-xyz".into()]);
        assert!(on);
        assert_eq!(id.as_deref(), Some("run-xyz"));
        assert!(rest.is_empty());

        let (on, _, rest) = take_resume_flag(vec!["--model".into(), "opus".into()]);
        assert!(!on);
        assert_eq!(rest, vec!["--model", "opus"]);
    }

    #[test]
    fn take_launcher_flags_handles_no_sandbox_and_double_dash() {
        let (resume, id, no_sb, rest) =
            take_launcher_flags(vec!["--no-sandbox".into(), "--model".into(), "opus".into()]);
        assert!(!resume && id.is_none() && no_sb);
        assert_eq!(rest, vec!["--model", "opus"]);

        let (resume, id, no_sb, rest) =
            take_launcher_flags(vec!["--".into(), "--no-sandbox".into()]);
        assert!(!resume && id.is_none() && !no_sb);
        assert_eq!(rest, vec!["--", "--no-sandbox"]);

        let (resume, id, no_sb, rest) = take_launcher_flags(vec![
            "--no-sandbox".into(),
            "--".into(),
            "--no-sandbox".into(),
            "--resume".into(),
        ]);
        assert!(!resume && id.is_none() && no_sb);
        assert_eq!(rest, vec!["--", "--no-sandbox", "--resume"]);

        let (resume, id, no_sb, rest) = take_launcher_flags(vec![
            "--resume".into(),
            "--no-sandbox".into(),
            "--".into(),
            "--resume".into(),
        ]);
        assert!(resume && id.is_none() && no_sb);
        assert_eq!(rest, vec!["--", "--resume"]);

        let (resume, id, no_sb, rest) =
            take_launcher_flags(vec!["--resume".into(), "--".into(), "--no-sandbox".into()]);
        assert!(resume && id.is_none() && !no_sb);
        assert_eq!(rest, vec!["--", "--no-sandbox"]);
    }

    #[test]
    fn overlays_show_lead_and_worker_sandbox_kinds() {
        let lead = sid("sess-lead");
        for (kind, expected) in [
            (SessionSandboxKind::MacosSeatbelt, "sandbox=macos-seatbelt"),
            (SessionSandboxKind::LinuxLandlock, "sandbox=linux-landlock"),
            (SessionSandboxKind::Harness, "sandbox=harness"),
            (SessionSandboxKind::None, "sandbox=none"),
        ] {
            let mut l = sess(
                "sess-lead",
                "claude",
                0,
                SessionState::Idle,
                SessionRole::Lead,
            );
            l.sandbox.kind = kind;
            let mut w = sess(
                "sess-w1",
                "codex",
                5,
                SessionState::Busy,
                SessionRole::Worker,
            );
            w.sandbox.kind = SessionSandboxKind::MacosSeatbelt;
            let sessions = vec![l, w];

            let list_overlay = render_session_overlay(&lead, &sessions, &lead);
            assert!(list_overlay.contains(expected), "{list_overlay}");
            assert!(
                list_overlay.contains("sess-w1  codex  busy  sandbox=macos-seatbelt"),
                "{list_overlay}"
            );

            let takeover = render_takeover_overlay(&lead, &sessions, &lead);
            assert!(takeover.contains(expected), "{takeover}");
        }
    }

    #[tokio::test]
    async fn resume_harness_id_is_rejected_before_daemon_connection() {
        let err = run(
            Some(PathBuf::from("/tmp/octryx-resume-test")),
            vec!["claude".into(), "--resume".into(), "session-abc".into()],
            false,
        )
        .await
        .unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("'session-abc' não é id de run do Octryx (run-…)"),
            "{message}"
        );
        assert!(message.contains("Veja `octryx runs`"), "{message}");
        assert!(
            message.contains("`claude --resume session-abc`"),
            "{message}"
        );
    }

    #[test]
    fn implicit_resume_never_picks_stale_checkpoint_during_transition() {
        let root = Path::new("/tmp/example");
        let old = paused_run("run-old", root, "2026-01-01T00:00:00Z");
        for state in [RunStatus::Pausing, RunStatus::Resuming, RunStatus::Active] {
            let mut live = paused_run("run-live", root, "2026-01-02T00:00:00Z");
            live.status = state;
            assert!(
                pick_latest_paused(&[old.clone(), live], root)
                    .unwrap_err()
                    .to_string()
                    .contains("run-live")
            );
        }
    }

    #[test]
    fn pick_latest_paused_prefers_newest_and_rejects_ties() {
        let cwd = PathBuf::from("/tmp");
        let older = paused_run("run-old", &cwd, "2026-11-20T12:00:00Z");
        let newer = paused_run("run-new", &cwd, "2026-11-20T15:00:00Z");
        let picked = pick_latest_paused(&[older.clone(), newer.clone()], &cwd).unwrap();
        assert_eq!(picked.as_str(), "run-new");

        let twin_a = paused_run("run-a", &cwd, "2026-11-20T15:00:00Z");
        let twin_b = paused_run("run-b", &cwd, "2026-11-20T15:00:00Z");
        let err = pick_latest_paused(&[twin_a, twin_b], &cwd).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("informe o id"), "{msg}");
        assert!(msg.contains("run-a"), "{msg}");
        assert!(msg.contains("run-b"), "{msg}");
    }

    #[test]
    fn approval_overlay_shows_oldest_or_empty() {
        let empty = render_approval_overlay(None);
        assert!(empty.contains("nenhum pedido pendente"), "{empty}");
        let req: ApprovalRequest = serde_json::from_value(serde_json::json!({
            "approval_id": "appr-1",
            "session_id": "sess-w1",
            "role": "worker",
            "task_id": "TASK-1",
            "tool": "Bash",
            "summary": "git checkout main",
            "rule": "ask-checkout",
            "targets": ["/repo/main"],
            "requested_at": "2026-11-20T20:00:00Z",
            "expires_at": "2026-11-20T20:02:00Z"
        }))
        .unwrap();
        let shown = render_approval_overlay(Some(&req));
        assert!(shown.contains("appr-1"), "{shown}");
        assert!(shown.contains("git checkout main"), "{shown}");
        assert!(shown.contains("alvos   /repo/main"), "{shown}");
        assert!(shown.contains("[y/n]"), "{shown}");
    }

    #[test]
    fn events_overlay_keeps_last_thirty() {
        use chrono::{TimeZone, Utc};
        use octryx_core::{EventBuilder, EventId, Participant, Subject};

        let ts = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();
        let events: Vec<Event> = (0..35)
            .map(|i| {
                EventBuilder::new(Subject::parse("runs.run-lead.tick").unwrap(), "tick")
                    .payload(serde_json::json!({ "n": i }))
                    .build_with_source(Participant::Core, EventId::new(), ts)
            })
            .collect();
        let shown = render_events_overlay(&events);
        assert!(shown.contains("qualquer tecla volta"), "{shown}");
        assert_eq!(shown.matches(" tick ").count(), 30);
    }

    #[test]
    fn takeover_overlay_lists_sessions() {
        let lead = sid("sess-lead");
        let sessions = vec![sess(
            "sess-lead",
            "claude",
            0,
            SessionState::Idle,
            SessionRole::Lead,
        )];
        let overlay = render_takeover_overlay(&lead, &sessions, &lead);
        assert!(overlay.contains("take over"), "{overlay}");
        assert!(overlay.contains("sess-lead"), "{overlay}");
    }
}

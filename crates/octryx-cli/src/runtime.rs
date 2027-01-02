//! Comandos humanos de continuidade. Nenhum argumento do lead é guardado no manifesto.
use crate::{ControlClient, launcher, resolve_data_dir, term};
use anyhow::{Context, Result, bail, ensure};
use octryx_core::{
    RunId,
    api::{
        METHOD_APPROVAL_LIST, METHOD_RUN_PAUSE, METHOD_RUN_RESUME, RunInfo, RunResumeParams,
        RunResumeResult, RunStatus,
    },
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    time::Duration,
};

fn choose(mut runs: Vec<RunInfo>, cwd: &Path, requested: Option<String>) -> Result<RunInfo> {
    runs.retain(|r| {
        launcher::same_workdir(&r.workdir, cwd)
            && !matches!(r.status, RunStatus::Ended | RunStatus::Ending)
    });
    if let Some(id) = requested {
        return runs
            .into_iter()
            .find(|r| r.run_id.as_str() == id)
            .context("run indisponível neste projeto");
    }
    match runs.len() {
        0 => bail!("nenhuma run ativa ou pausada nesta pasta"),
        1 => return Ok(runs.remove(0)),
        _ => {}
    }
    for (i, r) in runs.iter().enumerate() {
        eprintln!(
            "{}  {}  {}  {}",
            i + 1,
            r.run_id,
            crate::run_status_label(r.status),
            r.manifest
                .as_ref()
                .map_or_else(|| r.lead_session_id.to_string(), |m| m.lead.profile.clone())
        );
    }
    ensure!(
        io::stdin().is_terminal(),
        "várias runs. Use octryx continue ID_DA_RUN"
    );
    eprintln!("Escolha o número da run. Enter cancela.");
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    let index = answer
        .trim()
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .filter(|i| *i < runs.len())
        .context("seleção cancelada ou inválida")?;
    Ok(runs.remove(index))
}

async fn progress(dir: &Path, id: &RunId, start: tokio::time::Instant, operation: &str) {
    let phase = tokio::time::timeout(Duration::from_secs(1), async {
        let mut control = ControlClient::connect(dir).await.ok()?;
        let v = control
            .call("run.progress", json!({"run_id":id}))
            .await
            .ok()?;
        Some(format!(
            "{} ({}s)",
            v["stage"].as_str()?,
            v["stage_seconds"].as_u64()?
        ))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_else(|| operation.to_string());
    eprintln!("{id}  {phase}  {}s decorridos", start.elapsed().as_secs());
}

pub(crate) async fn transition(
    dir: &Path,
    client: &mut ControlClient,
    id: &RunId,
    method: &str,
    params: Value,
) -> Result<Value> {
    let start = tokio::time::Instant::now();
    let request = client.call(method, params);
    tokio::pin!(request);
    let op = if method == METHOD_RUN_PAUSE {
        "pausando"
    } else {
        "retomando"
    };
    eprintln!("{id}  {op}…");
    loop {
        tokio::select! {
            result=&mut request=>return result,
            ()=tokio::time::sleep(Duration::from_secs(5))=>progress(dir,id,start,op).await,
        }
    }
}

pub(crate) async fn resume(
    data: Option<PathBuf>,
    requested: Option<String>,
    mut with: Vec<String>,
) -> Result<()> {
    let dir = resolve_data_dir(data)?;
    let cwd = std::env::current_dir()?;
    let profile = if with.is_empty() {
        None
    } else {
        Some(with.remove(0))
    };
    if let Some(name) = &profile {
        launcher::require_known_profile(name, &cwd)?;
        let cfg = launcher::load_workdir_config(&cwd)?;
        let program = &cfg.agents[name].command;
        ensure!(
            !crate::doctor::executable_candidates(
                program,
                &std::env::var_os("PATH").unwrap_or_default()
            )
            .is_empty(),
            "cliente indisponível para {name}. Confira octryx doctor runtime"
        );
    }
    if with.first().is_some_and(|a| a == "--") {
        with.remove(0);
    }
    ensure!(
        !with.iter().any(|s| matches!(
            s.split('=').next(),
            Some(
                "--resume-id"
                    | "--resume"
                    | "--conversation"
                    | "--session-id"
                    | "--no-sandbox"
                    | "--with"
            )
        )),
        "opção de sessão conflitante. Use o ID da run antes de --with"
    );
    launcher::ensure_daemon(&dir).await?;
    let mut client = ControlClient::connect(&dir).await?;
    let mut run = choose(launcher::list_runs(&mut client).await?, &cwd, requested)?;
    let id = run.run_id.clone();
    if run.lead_no_sandbox {
        eprintln!("Aviso · esta run foi aberta sem o sandbox do Octryx.");
    }
    if with
        .iter()
        .any(|a| matches!(a.as_str(), "--yolo" | "--dangerously-skip-permissions"))
    {
        eprintln!("Aviso · a opção solicitada reduz proteções nativas do lead.");
    }
    let start = tokio::time::Instant::now();
    let mut paused_here = false;
    let mut joining = run.status == RunStatus::Resuming;
    loop {
        match run.status {
            RunStatus::Active => {
                let sessions = launcher::list_sessions(&mut client).await?;
                let lead = sessions
                    .iter()
                    .find(|s| s.session_id == run.lead_session_id)
                    .context("lead encerrando. Confira octryx runs")?;
                if with.is_empty() && profile.as_ref().is_none_or(|p| p == &lead.profile) {
                    return launcher::mux(&dir, &mut client, run.lead_session_id, id, "").await;
                }
                ensure!(
                    !joining && !paused_here,
                    "outra retomada já está ativa. Nenhuma flag aplicada. Use octryx attach --run {id}"
                );
                // Um daemon antigo pode recusar lead_args. Validar o protocolo antes de pausar.
                client
                    .call("run.progress", json!({"run_id":id}))
                    .await
                    .context("atualize o daemon antes de trocar o lead")?;
                eprintln!(
                    "O cliente ativo será reiniciado para aplicar o perfil e as opções solicitadas."
                );
                let result = transition(
                    &dir,
                    &mut client,
                    &id,
                    METHOD_RUN_PAUSE,
                    json!({"run_id":id,"reason":"user_pause"}),
                )
                .await?;
                run = serde_json::from_value(result)?;
                paused_here = true;
            }
            RunStatus::Paused => {
                ensure!(
                    !joining,
                    "outra tentativa de retomada terminou em PAUSED. Confira octryx runs inspect {id}"
                );
                if let Some(name) = profile
                    .as_deref()
                    .or_else(|| run.manifest.as_ref().map(|m| m.lead.profile.as_str()))
                {
                    warn_auth(name).await;
                }
                let (cols, rows) = term::size();
                let options = launcher::continue_options(profile.as_deref(), &with);
                let params = RunResumeParams {
                    expected_paused_at: None,
                    run_id: id.clone(),
                    lead_profile: profile,
                    lead_args: with,
                    env: std::env::vars().collect(),
                    cols,
                    rows,
                    no_sandbox: None,
                };
                let result: RunResumeResult = serde_json::from_value(
                    transition(
                        &dir,
                        &mut client,
                        &id,
                        METHOD_RUN_RESUME,
                        serde_json::to_value(params)?,
                    )
                    .await?,
                )?;
                for warning in result.divergences {
                    eprintln!("divergência: {warning}");
                }
                return launcher::mux(
                    &dir,
                    &mut client,
                    result.lead_session_id,
                    result.run_id,
                    &options,
                )
                .await;
            }
            RunStatus::Resuming | RunStatus::Pausing => {
                joining |= run.status == RunStatus::Resuming;
                ensure!(
                    start.elapsed() < Duration::from_secs(180),
                    "transição ainda em andamento. Consulte octryx runs inspect {id}"
                );
                progress(&dir, &id, start, crate::run_status_label(run.status)).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                run = serde_json::from_value(client.call("run.get", json!({"run_id":id})).await?)?;
            }
            _ => bail!("run encerrada"),
        }
    }
}

pub(crate) async fn inspect(client: &mut ControlClient, id: RunId, json: bool) -> Result<()> {
    let report = client.call("run.inspect", json!({"run_id":id})).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!(
        "{id}  {}  lead {}\n{} submissões · {} revisões · {} bloqueios",
        report["status"].as_str().unwrap_or("?"),
        report["lead"].as_str().unwrap_or("?"),
        report["submissions"],
        report["reviews"],
        report["blocks"]
    );
    for s in report["sessions"].as_array().into_iter().flatten() {
        println!(
            "{}  {}  {}  execução {}s  atenção {}s  último sinal {}",
            s["id"].as_str().unwrap_or("?"),
            s["profile"].as_str().unwrap_or("?"),
            s["state"]["state"].as_str().unwrap_or("?"),
            s["active_ms"].as_u64().unwrap_or_default() / 1000,
            s["attention_ms"].as_u64().unwrap_or_default() / 1000,
            s["activity"]["last_signal"].as_str().unwrap_or("—")
        );
    }
    for task in report["tasks"].as_array().into_iter().flatten() {
        println!(
            "{}  {}  rodada {}{}",
            task["id"].as_str().unwrap_or("?"),
            task["status"].as_str().unwrap_or("?"),
            task["round"],
            if task["orphan"] == true {
                "  sem worker ativo"
            } else {
                ""
            }
        );
    }
    for event in report["recent_failures"].as_array().into_iter().flatten() {
        println!("{}  {}  {}", event[0], event[1], event[2]);
    }
    Ok(())
}

async fn auth_status() -> Option<bool> {
    if std::env::var_os(octryx_core::api::SESSION_TOKEN_ENV).is_some() {
        return None;
    }
    let tmp = tempfile::tempdir().ok()?;
    let binary = crate::doctor::executable_candidates("claude", &std::env::var_os("PATH")?)
        .into_iter()
        .next()?
        .canonicalize()
        .ok()?;
    let out = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::process::Command::new(binary)
            .args(["auth", "status", "--json"])
            .current_dir(tmp.path())
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    serde_json::from_slice::<Value>(&out.stdout).ok()?["loggedIn"].as_bool()
}

pub(crate) async fn warn_auth(profile: &str) {
    if profile == "claude" && io::stdin().is_terminal() && auth_status().await == Some(false) {
        eprintln!(
            "Claude sem login. Use Ctrl-] r no terminal do lead para renovar com confirmação."
        );
    }
}

async fn snapshot(client: &mut ControlClient) -> Result<Value> {
    let ping = client.call("system.ping", Value::Null).await?;
    let pending = client.call(METHOD_APPROVAL_LIST, json!({})).await?;
    let sessions = launcher::list_sessions(client)
        .await?
        .into_iter()
        .filter(|s| s.ended_at.is_none())
        .map(|s| json!({"id":s.session_id,"profile":s.profile,"state":s.state,"sandbox":s.sandbox}))
        .collect::<Vec<_>>();
    let mut runs = Vec::new();
    for run in launcher::list_runs(client)
        .await?
        .into_iter()
        .filter(|r| r.status != RunStatus::Ended)
    {
        let report = client
            .call("run.inspect", json!({"run_id":run.run_id}))
            .await
            .ok();
        runs.push(json!({"id":run.run_id,"status":run.status,"inspection":report}));
    }
    Ok(
        json!({"version":ping["version"],"uptime_ms":ping["uptime_ms"],"sessions":sessions,"runs":runs,"pending_approvals":pending["pending"].as_array().map(Vec::len)}),
    )
}

pub(crate) async fn doctor(data: Option<PathBuf>, json: bool, skip: bool) -> Result<()> {
    let dir = resolve_data_dir(data)?;
    let skip = skip || std::env::var_os(octryx_core::api::SESSION_TOKEN_ENV).is_some();
    let daemon = match ControlClient::connect(&dir).await {
        Ok(mut c) => tokio::time::timeout(Duration::from_secs(5), snapshot(&mut c))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(json!({"status":"unavailable"})),
        Err(_) => json!({"status":"offline"}),
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut adapters = json!({});
    for (name, program) in [
        ("codex", "codex"),
        ("claude", "claude"),
        ("kiro", "kiro-cli"),
        ("agy", "agy"),
    ] {
        let binary = crate::doctor::executable_candidates(program, &path)
            .into_iter()
            .next();
        adapters[name] = json!({"installed":binary.is_some(),"compatible":null});
        if !skip
            && let Some(bin) = binary
            && let Some(adapter) = octryx_adapters::adapter_for_harness(name)
            && let Ok(output) = crate::doctor::read_harness_version(&bin, adapter.as_ref()).await
        {
            let check = adapter.check_version(&output);
            adapters[name] = json!({"installed":true,"tested":check.tested_version,"observed":check.observed_version,"compatible":check.warning.is_none()});
        }
    }
    let auth = if skip { None } else { auth_status().await };
    let disk = std::process::Command::new("df")
        .arg("-Pk")
        .arg(
            dir.ancestors()
                .find(|d| d.exists())
                .unwrap_or(Path::new("/")),
        )
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8(o.stdout)
                .ok()?
                .lines()
                .nth(1)?
                .split_whitespace()
                .nth(3)?
                .parse::<u64>()
                .ok()
        });
    let report = json!({"cli":env!("CARGO_PKG_VERSION"),"daemon":daemon,"available_kib":disk,"adapters":adapters,"claude_logged_in":auth});
    if !json {
        println!(
            "Diagnóstico do runtime · null indica informação indisponível. Silêncio do PTY não confirma espera do provedor."
        );
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

pub(crate) const VERIFY: &str = ".verify-after-update";
async fn verify_paused(dir: &Path) -> Result<()> {
    let mut client = ControlClient::connect(dir).await?;
    ensure!(
        client.call("system.ping", Value::Null).await?["version"] == env!("CARGO_PKG_VERSION"),
        "versões diferentes"
    );
    for run in launcher::list_runs(&mut client)
        .await?
        .into_iter()
        .filter(|r| r.status == RunStatus::Paused)
    {
        let m = run.manifest.context("checkpoint ausente")?;
        let cfg = launcher::load_workdir_config(&run.workdir)?;
        for s in std::iter::once(&m.lead).chain(&m.sessions) {
            let profile = cfg.agents.get(&s.profile).context("perfil ausente")?;
            ensure!(
                octryx_adapters::adapter_for_harness(&profile.adapter).is_some(),
                "adaptador desconhecido em {}",
                run.run_id
            );
            if let Some(reference) = &s.checkpoint_ref {
                ensure!(
                    reference.starts_with("refs/octryx/checkpoints/")
                        && tokio::process::Command::new("git")
                            .arg("-C")
                            .arg(&run.workdir)
                            .args(["show-ref", "--verify", "--quiet", reference])
                            .stdin(std::process::Stdio::null())
                            .kill_on_drop(true)
                            .output()
                            .await?
                            .status
                            .success(),
                    "checkpoint ausente em {}",
                    run.run_id
                );
            }
        }
    }
    Ok(())
}

pub(crate) async fn post_update(dir: &Path) {
    let marker = dir.join(VERIFY);
    if !marker.is_file() {
        return;
    }
    match tokio::time::timeout(Duration::from_secs(10), verify_paused(dir)).await {
        Ok(Ok(())) => {
            let _ = std::fs::remove_file(marker);
            eprintln!("Pós-update verificado · daemon, checkpoints pausados e adaptadores.");
        }
        Ok(Err(e)) => eprintln!("Aviso pós-update · {e}. Consulte octryx doctor runtime."),
        Err(_) => eprintln!("Verificação pós-update pendente. Consulte octryx doctor runtime."),
    }
}

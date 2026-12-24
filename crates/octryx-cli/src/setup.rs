//! Assistente local. Não inicia o daemon nem executa clientes para consultar login.
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use octryx_core::{AgentProfile, OctryxConfig, SandboxProfile};
use tempfile::NamedTempFile;
use toml_edit::{Array, DocumentMut, Item, Table, value};

#[derive(Debug, clap::Subcommand)]
pub enum ConfigAction {
    /// Mostra cada campo com origem default, global ou project.
    Show,
}

#[derive(Debug, Default, clap::Args)]
pub struct Args {
    /// Grava no octryx.toml deste diretório.
    #[arg(long)]
    project: bool,
    /// Aceita as opções e os valores sugeridos sem abrir perguntas.
    #[arg(long)]
    yes: bool,
    #[arg(long)]
    lead: Option<String>,
    #[arg(long)]
    lead_model: Option<String>,
    #[arg(long)]
    worker: Option<String>,
    #[arg(long)]
    worker_model: Option<String>,
    #[arg(long)]
    reviewer: Option<String>,
    #[arg(long)]
    reviewer_model: Option<String>,
    /// strict exige liberações configuradas com octryx sandbox setup.
    #[arg(long, value_parser=["standard","strict"])]
    sandbox_profile: Option<String>,
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    max_concurrent: Option<u32>,
    #[arg(long, value_parser=clap::value_parser!(u32).range(1..))]
    max_minutes: Option<u32>,
    #[arg(long, value_parser=["on","off"])]
    notifications: Option<String>,
}

fn home() -> Result<PathBuf> {
    std::env::home_dir()
        .filter(|p| p.is_absolute())
        .context("HOME não encontrado")
}

pub fn require_human() -> Result<()> {
    let env = crate::client::SandboxEnv::from_process();
    ensure!(
        !env.codex_sandbox
            && !env.octryx_session
            && std::env::var_os("OCTRYX_SESSION_ID").is_none()
            && !octryx_confinement::is_confined(std::process::id()),
        "somente o humano fora das sessões e do sandbox pode alterar a configuração"
    );
    Ok(())
}

pub fn read_existing(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_file(),
            "{} precisa ser um arquivo regular",
            path.display()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    Ok(Some(
        fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?,
    ))
}

/// Grava com permissão privada no mesmo diretório. Não segue links nem reutiliza backups.
pub fn save(path: &Path, old: Option<&str>, updated: &str) -> Result<()> {
    require_human()?;
    ensure!(
        read_existing(path)?.as_deref() == old,
        "configuração alterada durante o assistente, repita a operação"
    );
    if old == Some(updated) {
        return Ok(());
    }
    let dir = path.parent().context("diretório de configuração ausente")?;
    fs::create_dir_all(dir)?;
    let mut pending = NamedTempFile::new_in(dir)?;
    pending.write_all(updated.as_bytes())?;
    pending.as_file().sync_all()?;
    if let Some(old) = old {
        let mut backup = tempfile::Builder::new()
            .prefix(&format!(
                "{}.",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))
            .suffix(".bak")
            .tempfile_in(dir)?;
        backup.write_all(old.as_bytes())?;
        backup.as_file().sync_all()?;
        let (_, backup_path) = backup.keep()?;
        eprintln!("Cópia anterior em {}", backup_path.display());
        pending.persist(path)?;
    } else {
        pending.persist_noclobber(path)?;
    }
    Ok(())
}

pub fn prompt(question: &str, default: &str) -> Result<String> {
    eprint!("{question} [{}] ", default.escape_default());
    io::stderr().flush()?;
    let mut input = String::new();
    ensure!(
        io::stdin().read_line(&mut input)? > 0,
        "entrada encerrada, operação cancelada"
    );
    Ok(if input.trim().is_empty() {
        default.to_owned()
    } else {
        input.trim().to_owned()
    })
}

pub fn confirm(question: &str) -> Result<bool> {
    Ok(matches!(
        prompt(question, "s/N")?.to_ascii_lowercase().as_str(),
        "s" | "sim" | "y" | "yes"
    ))
}

pub fn offer_first_run() -> Result<bool> {
    if Path::new("octryx.toml").try_exists()?
        || OctryxConfig::global_path(&home()?).try_exists()?
        || require_human().is_err()
    {
        return Ok(false);
    }
    confirm("Deseja configurar o Octryx agora? Você também pode rodar octryx setup depois.")
}

pub fn show(json: bool) -> Result<()> {
    let (cfg, sources) = OctryxConfig::load_with_sources(&std::env::current_dir()?, &home()?)
        .map_err(anyhow::Error::msg)?;
    if json {
        println!("{}", serde_json::json!({"config":cfg,"sources":sources}));
    } else {
        let doc: DocumentMut = cfg.to_toml_string()?.parse()?;
        print_fields(doc.as_table(), "", &sources);
    }
    Ok(())
}

fn print_fields(table: &Table, prefix: &str, sources: &octryx_core::config::ConfigSources) {
    for (key, item) in table {
        let name = format!("{prefix}{key}");
        if let Some(child) = item.as_table() {
            print_fields(child, &format!("{name}."), sources);
        } else {
            println!("{name} = {}  [{}]", item.to_string().trim(), sources[&name]);
        }
    }
}

pub async fn run(args: Args, data_dir: Option<PathBuf>, json: bool) -> Result<()> {
    require_human()?;
    ensure!(
        args.yes || io::stdin().is_terminal(),
        "use --yes para configurar sem terminal"
    );
    let cwd = std::env::current_dir()?;
    let home = home()?;
    let target = if args.project {
        cwd.join("octryx.toml")
    } else {
        OctryxConfig::global_path(&home)
    };
    let old = read_existing(&target)?;
    let preview = |text: &str| {
        let (global, project) = if args.project {
            (None, Some(text))
        } else {
            (Some(text), Some(""))
        };
        OctryxConfig::preview(&cwd, &home, global, project).map_err(anyhow::Error::msg)
    };
    let raw = old.as_deref().unwrap_or_default();
    let (cfg, sources) = preview(raw)?;
    let mut doc: DocumentMut = raw.parse()?;
    configure(&args, &cfg, &sources, &mut doc)?;
    let updated = doc.to_string();
    let (validated, _) = preview(&updated)?;
    eprintln!(
        "Destino {:?} • sandbox {:?} • {} workers • {} min por rodada • notificações {}",
        target,
        validated.policy.sandbox_profile,
        validated.run.max_concurrent,
        validated.guardrails.max_minutes,
        if validated.notify.command.is_empty() {
            "off"
        } else {
            "on"
        }
    );
    if !args.yes && !confirm("Gravar configuração?")? {
        eprintln!("Operação cancelada.");
        return Ok(());
    }
    save(&target, old.as_deref(), &updated)?;
    eprintln!("Configuração salva. Diagnóstico sem executar clientes.");
    let code = crate::doctor::run(data_dir, json, false, true).await?;
    if code != 0 {
        eprintln!("Confira os erros do diagnóstico antes de iniciar uma sessão.");
    }
    Ok(())
}

struct Choice {
    role: &'static str,
    name: String,
    profile: AgentProfile,
}

impl Args {
    fn ask(&self, question: &str, supplied: Option<&str>, default: &str) -> Result<String> {
        match supplied {
            Some(text) => Ok(text.to_owned()),
            None if self.yes => Ok(default.to_owned()),
            None => prompt(question, default),
        }
    }

    fn choose(
        &self,
        cfg: &OctryxConfig,
        role: &'static str,
        supplied: &Option<String>,
        model: &Option<String>,
        default: &str,
    ) -> Result<Choice> {
        let name = self.ask(&format!("Perfil {role}"), supplied.as_deref(), default)?;
        let mut profile = cfg
            .agents
            .get(&name)
            .with_context(|| format!("perfil desconhecido {name:?}"))?
            .clone();
        let selected = self.ask(
            &format!("Modelo {role} (- usa o padrão do cliente)"),
            model.as_deref(),
            profile.model.as_deref().unwrap_or("-"),
        )?;
        profile.model = (selected != "-").then_some(selected);
        if profile.model.is_some() || profile.effort.is_some() {
            let adapter = octryx_adapters::adapter_for_harness(&profile.adapter)
                .context("adapter sem suporte a modelo ou esforço")?;
            octryx_adapters::profile_model_args(&*adapter, &profile, &[])?;
        }
        Ok(Choice {
            role,
            name,
            profile,
        })
    }
}

pub(crate) fn section<'a>(parent: &'a mut Table, key: &str) -> Result<&'a mut Table> {
    parent
        .entry(key)
        .or_insert(Item::Table(Table::new()))
        .as_table_mut()
        .with_context(|| format!("use uma tabela [{key}] na configuração TOML"))
}

fn configure(
    args: &Args,
    cfg: &OctryxConfig,
    sources: &octryx_core::config::ConfigSources,
    doc: &mut DocumentMut,
) -> Result<()> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut installed = Vec::new();
    eprintln!("Perfis disponíveis (sem consultar versão, login ou Chaves):");
    for (name, profile) in &cfg.agents {
        let candidates = crate::doctor::executable_candidates(&profile.command, &path);
        if let Some(binary) = candidates.first() {
            installed.push(name.as_str());
            eprintln!("  {name:?} → {binary:?}");
        } else {
            eprintln!("  {name:?} → {:?} ausente no PATH", profile.command);
        }
    }
    let first = installed
        .first()
        .copied()
        .or_else(|| cfg.agents.keys().next().map(String::as_str))
        .context("nenhum perfil configurado")?;
    let lead = args.choose(
        cfg,
        "lead",
        &args.lead,
        &args.lead_model,
        cfg.roles.lead.as_ref().map_or(first, |r| &r.profile),
    )?;
    let worker = args.choose(
        cfg,
        "worker",
        &args.worker,
        &args.worker_model,
        cfg.roles.worker.as_ref().map_or(&lead.name, |r| &r.profile),
    )?;
    let reviewer_default = if sources["roles.reviewer.profile"] != "default" {
        &cfg.roles.reviewer.profile
    } else {
        installed
            .into_iter()
            .find(|name| *name != worker.name)
            .unwrap_or(&worker.name)
    };
    let reviewer = args.choose(
        cfg,
        "reviewer",
        &args.reviewer,
        &args.reviewer_model,
        reviewer_default,
    )?;
    write_roles(
        doc,
        cfg,
        [lead, worker, reviewer],
        args.project && !sources.values().any(|s| s == "global"),
    )?;

    eprintln!(
        "standard aplica as regras usuais. strict restringe leituras, escritas e domínios às liberações de octryx sandbox setup."
    );
    let current = if cfg.policy.sandbox_profile == SandboxProfile::Strict {
        "strict"
    } else {
        "standard"
    };
    let selected = args.ask(
        "Sandbox (standard/strict)",
        args.sandbox_profile.as_deref(),
        current,
    )?;
    ensure!(
        matches!(selected.as_str(), "standard" | "strict"),
        "use standard ou strict"
    );
    if selected != current || args.sandbox_profile.is_some() {
        section(doc.as_table_mut(), "policy")?["sandbox_profile"] = value(selected);
    }

    for (group, field, label, supplied, old) in [
        (
            "run",
            "max_concurrent",
            "Workers simultâneos",
            args.max_concurrent,
            cfg.run.max_concurrent,
        ),
        (
            "guardrails",
            "max_minutes",
            "Minutos por rodada",
            args.max_minutes,
            cfg.guardrails.max_minutes,
        ),
    ] {
        let updated = match supplied {
            Some(n) => n,
            None if args.yes => old,
            None => prompt(label, &old.to_string())?.parse::<u32>()?,
        };
        if supplied.is_some() || updated != old {
            ensure!(updated > 0, "{label} deve ser maior que zero");
            section(doc.as_table_mut(), group)?[field] = value(i64::from(updated));
        }
    }
    let enabled = !cfg.notify.command.is_empty();
    match args
        .ask(
            "Notificações (on/off)",
            args.notifications.as_deref(),
            if enabled { "on" } else { "off" },
        )?
        .as_str()
    {
        "off" if enabled || args.notifications.is_some() => {
            section(doc.as_table_mut(), "notify")?["command"] = value(Array::new())
        }
        "on" if !enabled => {
            let command = octryx_core::config::NotifyConfig::default()
                .command
                .into_iter()
                .collect::<Array>();
            section(doc.as_table_mut(), "notify")?["command"] = value(command);
        }
        "on" | "off" => {}
        _ => bail!("use on ou off para notificações"),
    }
    Ok(())
}

fn write_roles(
    doc: &mut DocumentMut,
    cfg: &OctryxConfig,
    choices: [Choice; 3],
    project_only: bool,
) -> Result<()> {
    for choice in &choices {
        let current = &cfg.agents[&choice.name];
        let mut name = choice.name.clone();
        if choice.profile.model != current.model {
            if project_only && !doc.contains_key("agents") {
                // No projeto sem global, uma tabela parcial substituiria todos os outros perfis.
                doc["agents"] = Item::Table(toml_edit::ser::to_document(&cfg.agents)?.into_table());
            }
            if choice.profile.model.is_none()
                || choices
                    .iter()
                    .any(|c| c.name == choice.name && c.profile.model != choice.profile.model)
            {
                name = format!("{}-{}", choice.name, choice.role);
                ensure!(
                    cfg.agents
                        .get(&name)
                        .is_none_or(|existing| existing == &choice.profile),
                    "o perfil {name:?} já existe com outros valores, escolha outro perfil"
                );
                section(doc.as_table_mut(), "agents")?[&name] =
                    Item::Table(toml_edit::ser::to_document(&choice.profile)?.into_table());
            } else if let Some(model) = &choice.profile.model {
                section(section(doc.as_table_mut(), "agents")?, &name)?["model"] =
                    value(model.clone());
            }
        }
        eprintln!(
            "{} → {:?}, modelo {:?}",
            choice.role,
            name,
            choice.profile.model.as_deref().unwrap_or("padrão")
        );
        section(section(doc.as_table_mut(), "roles")?, choice.role)?["profile"] = value(name);
    }
    Ok(())
}

use anyhow::{Result, ensure};
use octryx_core::workspace::{FILE, Workspace};
use serde_json::json;
use std::{io::Write, os::unix::process::CommandExt, path::Path, process::Command};

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Simula uma ação e propõe restrições por função. Só grava após confirmação.
    Permissions(Permissions),
    /// Descobre a raiz Git ou os repositórios filhos, sem gravar.
    List,
    /// Grava o manifesto descoberto sem sobrescrever arquivos.
    Init,
    /// Mostra ordem de integração e pendências da release.
    Status,
    /// Abre o lead na raiz do projeto configurado.
    Run {
        id: String,
        profile: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

pub fn run(action: Action, data: Option<&Path>, json: bool) -> Result<()> {
    let dir = std::env::current_dir()?;
    let configured = Workspace::configured(&dir).map_err(anyhow::Error::msg)?;
    let exists = configured.is_some();
    let ws = match configured {
        Some(ws) => ws,
        None => Workspace::discover(&dir).map_err(anyhow::Error::msg)?,
    };
    match action {
        Action::Permissions(args) => {
            ensure!(exists, "execute workspace init primeiro");
            return permissions(ws, args, json);
        }
        Action::Init => {
            ensure!(!exists, "workspace já configurado");
            ensure!(
                !ws.manifest.projects.is_empty(),
                "nenhum repositório descoberto"
            );
            let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
            tmp.write_all(ws.manifest.encode().map_err(anyhow::Error::msg)?.as_bytes())?;
            tmp.persist_noclobber(dir.join(FILE))?;
        }
        Action::Run { id, profile, args } => {
            ensure!(
                exists,
                "execute octryx workspace init antes de abrir um projeto"
            );
            let p = ws.project(&id).map_err(anyhow::Error::msg)?;
            let path = ws.root.join(&p.path);
            ensure!(
                Workspace::configured(&path)
                    .map_err(anyhow::Error::msg)?
                    .as_ref()
                    .is_some_and(|w| w.root == ws.root && w.selected.as_ref() == Some(&id)),
                "seleção ambígua"
            );
            crate::launcher::load_workdir_config(&path)?
                .agents
                .get(&profile)
                .ok_or_else(|| anyhow::anyhow!("perfil desconhecido"))?;
            let mut cmd = Command::new(std::env::current_exe()?);
            if let Some(data) = data {
                cmd.arg("--data-dir").arg(std::path::absolute(data)?);
            }
            return Err(cmd.current_dir(path).arg(profile).args(args).exec().into());
        }
        _ => {}
    }
    let order = ws.manifest.order().map_err(anyhow::Error::msg)?;
    let mut projects = Vec::new();
    for id in &order {
        let p = ws.project(id).map_err(anyhow::Error::msg)?;
        let path = ws.root.join(&p.path).canonicalize()?;
        let mut row = serde_json::to_value(p)?;
        row["path"] = json!(path);
        let pending = if !ws.ready(p, false) {
            "confirmar PR, head e target na base local"
        } else if !ws.ready(p, true) {
            "conferir tag local"
        } else {
            "pronto"
        };
        row["next"] = json!(pending);
        if !json {
            let selected = if ws.selected.as_ref() == Some(id) {
                "*"
            } else {
                " "
            };
            println!(
                "{selected} {id}  {}  base={}  dependências={}  PR={}  {pending}",
                path.display(),
                p.base,
                p.depends_on.join(","),
                p.pr.map_or("-".into(), |n| n.to_string())
            );
        }
        projects.push(row);
    }
    if json {
        println!(
            "{}",
            json!({"root":ws.root,"selected":ws.selected,"projects":projects,"order":order,"release":ws.manifest.release})
        );
    } else if projects.is_empty() {
        println!("Nenhum repositório encontrado.");
    } else if ws.selected.is_none() {
        println!("Nenhum projeto selecionado. Use octryx workspace run <id> <perfil>.");
    }
    Ok(())
}

#[derive(Debug, clap::Args)]
pub struct Permissions {
    id: String,
    function: String,
    /// Ação do catálogo da função a simular.
    #[arg(long)]
    action: Option<String>,
    /// Recurso relativo ao projeto.
    #[arg(long)]
    path: Option<std::path::PathBuf>,
    /// Escopo de escrita da tarefa (caminho, pasta/** ou **).
    #[arg(long)]
    task_path: Vec<String>,
    /// Negação adicional para esta função, repetível.
    #[arg(long)]
    deny: Vec<String>,
    /// Limita o lead a criar tarefas, delegar e consultar o estado.
    #[arg(long)]
    delegate_only: bool,
    /// Pede confirmação para salvar a proposta no manifesto.
    #[arg(long)]
    apply: bool,
}

pub(crate) fn within(root: &Path, path: &Path, allowed: &[String]) -> bool {
    use std::os::unix::fs::MetadataExt;
    if path.as_os_str().is_empty() || !allowed.iter().any(|p| path.starts_with(p)) {
        return false;
    }
    let mut current = root.to_owned();
    for component in path.components() {
        let std::path::Component::Normal(name) = component else {
            return false;
        };
        let name = name.to_string_lossy();
        if name.contains(['\\', ':']) || octryx_core::access::private_component(&name) {
            return false;
        }
        current.push(name.as_ref());
        match current.symlink_metadata() {
            Ok(m) if m.is_dir() || m.is_file() && m.nlink() == 1 => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }
    true
}

fn permissions(mut ws: Workspace, mut args: Permissions, json: bool) -> Result<()> {
    use crate::setup;
    use anyhow::Context;
    use toml_edit::{Array, DocumentMut, value};
    let file = ws.root.join(FILE);
    let raw = setup::read_existing(&file)?.context("manifesto ausente")?;
    let home = std::env::home_dir().context("HOME ausente")?;
    ws.selected = Some(args.id.clone());
    let index = ws
        .manifest
        .projects
        .iter()
        .position(|p| p.id == args.id)
        .context("projeto desconhecido")?;
    let dir = ws.root.join(&ws.manifest.projects[index].path);
    let (before, sources) = ws.policy(&home).map_err(anyhow::Error::msg)?;
    let original = before
        .function(&args.function)
        .context("função fora do workflow")?;
    if args.delegate_only {
        use octryx_core::api::tools;
        ensure!(
            original.kind() == "lead" && original.allows(tools::SPAWN_AGENT),
            "informe um lead com delegação"
        );
        args.deny.extend(
            original
                .allow
                .iter()
                .chain(&original.ask)
                .filter(|a| {
                    !matches!(
                        a.as_str(),
                        "agent.delegate"
                            | "task.create"
                            | tools::CREATE_TASK
                            | tools::SPAWN_AGENT
                            | tools::STATUS
                    )
                })
                .cloned(),
        );
    }
    for deny in &args.deny {
        ensure!(original.permits(deny), "ação ausente ou já negada");
        let items = ws.manifest.projects[index]
            .access
            .functions
            .entry(args.function.clone())
            .or_default();
        if !items.contains(deny) {
            items.push(deny.clone());
        }
    }
    let (after, _) = ws.policy(&home).map_err(anyhow::Error::msg)?;
    let f = after.function(&args.function).context("função ausente")?;
    let project = ws.current().map_err(anyhow::Error::msg)?;
    let action = args.action.as_deref().unwrap_or_default();
    let allowed = f.permits(action)
        && match (&args.path, action) {
            (Some(path), "project.read" | "snapshot.read") => within(&dir, path, &f.read),
            (Some(path), "contract.write" | "patch.apply") => {
                within(&dir, path, &f.write)
                    && (args.task_path.is_empty()
                        || args.task_path.iter().any(|p| {
                            p == "**"
                                || path == Path::new(p)
                                || p.strip_suffix("/**").is_some_and(|r| path.starts_with(r))
                        }))
            }
            (None, _) => true,
            _ => false,
        };
    let prefix = format!("functions.{}.", args.function);
    let sources: std::collections::BTreeMap<_, _> = sources
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix) && !k.contains(".commands"))
        .collect();
    let result = json!({"project":args.id,"function":args.function,"action":args.action,"allowed":allowed,
        "requires_approval":allowed && f.ask.iter().any(|a|a==action),
        "sources":sources,"workspace":ws.manifest.access,"repository":project.access,
        "task":args.task_path,"effective":{"allow":f.allow,"ask":f.ask,"read":f.read,"write":f.write,"checks":f.checks,"domains":after.sandbox.strict.domains,"credentials":after.sandbox.strict.read}});
    if json {
        println!("{result}");
    } else {
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    if args.apply {
        setup::require_human()?;
        ensure!(
            !args.deny.is_empty(),
            "informe --deny ou --delegate-only para propor uma alteração"
        );
        let mut doc = raw.parse::<DocumentMut>()?;
        let table = doc["projects"]
            .as_array_of_tables_mut()
            .and_then(|a| a.get_mut(index))
            .context("use [[projects]]")?;
        ensure!(
            table.get("id").and_then(|v| v.as_str()) == Some(&args.id),
            "projeto alterado"
        );
        let functions = setup::section(setup::section(table, "access")?, "functions")?;
        let mut items = Array::new();
        for item in &project.access.functions[&args.function] {
            items.push(item.as_str());
        }
        functions[&args.function] = value(items);
        let updated = doc.to_string();
        ensure!(updated.len() <= 65536, "manifesto excede o limite");
        if setup::confirm("Gravar as restrições propostas neste projeto?")? {
            setup::save(&file, Some(&raw), &updated)?;
        }
    }
    Ok(())
}

use anyhow::{Result, ensure};
use octryx_core::workspace::{FILE, Workspace};
use serde_json::json;
use std::{io::Write, os::unix::process::CommandExt, path::Path, process::Command};

#[derive(Debug, clap::Subcommand)]
pub enum Action {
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

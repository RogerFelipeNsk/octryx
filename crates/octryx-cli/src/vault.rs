use anyhow::{Result, bail, ensure};
use std::{
    io::{self, IsTerminal},
    path::Path,
};
pub fn check(root: &Path, perfil: &str) -> &'static str {
    octryx_client::board::check(root, perfil)
}
#[derive(Debug, clap::Args)]
pub struct Args {
    #[arg(long)]
    perfil: String,
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    /// Recebe uma linha pela entrada padrão redirecionada. Substitui a anterior.
    Guardar {
        #[arg(long, value_parser=clap::value_parser!(u32).range(1..=31536000))]
        ttl: u32,
    },
    Status,
    Revogar,
}

pub fn run(args: Args, json: bool) -> Result<()> {
    octryx_client::settings::require_human()?;
    let root = super::prepare::root()?;
    ensure!(
        !args.perfil.starts_with("@") || args.perfil == "@monday",
        "perfil reservado"
    );
    let name = if args.perfil == "@monday" {
        "@monday"
    } else {
        &args.perfil
    };
    let result = match args.action {
        Action::Guardar { ttl } => {
            if io::stdin().is_terminal() {
                bail!("use entrada padrão redirecionada, sem expor a credencial no terminal")
            }
            if name != "@monday" {
                let (cfg, _) = super::prepare::config(&root)?;
                ensure!(cfg.agents.contains_key(name), "perfil ausente");
            }
            octryx_client::board::store(&root, name, ttl, io::stdin().lock())?;
            "armazenada"
        }
        Action::Status => check(&root, &args.perfil),
        Action::Revogar => {
            octryx_client::board::revoke(&root, name)?;
            "revogada"
        }
    };
    if json {
        println!("{}", serde_json::json!({"estado":result}))
    } else {
        println!("{result}")
    }
    Ok(())
}

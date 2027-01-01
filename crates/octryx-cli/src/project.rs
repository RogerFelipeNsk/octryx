//! Subcomando `octryx projeto`: consulta (`status`) e vínculo confirmado (`vincular`) de `octryx/projeto.toml`.

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use octryx_core::project::{
    BindingStatus, ResolvedProject, bind_project_confirmed, is_managed_worktree, registry_path,
    resolve_project,
};
use serde_json::json;

use crate::client::resolve_data_dir;

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// Mostra o ID detectado em octryx/projeto.toml, o estado do vínculo e as pastas vinculadas.
    Status,
    /// Vincula esta pasta ao ID de projeto em octryx/projeto.toml após confirmação humana.
    Vincular {
        /// Confirma o vínculo sem pergunta interativa (ainda exige execução humana fora de sessões e sandbox).
        #[arg(long)]
        confirmar: bool,
    },
}

pub fn run(action: Action, data_dir: Option<PathBuf>, json: bool) -> Result<()> {
    let data_dir = resolve_data_dir(data_dir)?;
    let cwd = std::env::current_dir().context("falha ao obter diretório atual")?;
    match action {
        Action::Status => run_status(&cwd, &data_dir, json),
        Action::Vincular { confirmar } => run_vincular(&cwd, &data_dir, confirmar, json),
    }
}

fn run_status(cwd: &Path, data_dir: &Path, json: bool) -> Result<()> {
    let reg_path = registry_path(data_dir);
    let resolved = resolve_project(cwd, data_dir)?;
    let Some(resolved) = resolved else {
        let managed = is_managed_worktree(cwd, data_dir);
        let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "project_id": serde_json::Value::Null,
                    "status": "absent",
                    "workdir": canonical,
                    "managed_worktree": managed,
                    "linked_dirs": [],
                    "registry_path": reg_path,
                }))?
            );
        } else {
            println!("projeto: (sem octryx/projeto.toml)");
            println!("estado: ausente");
            println!("pasta: {}", canonical.display());
            if managed {
                println!("worktree gerenciado: sim (não conta como segunda pasta)");
            }
            println!("pastas vinculadas: nenhuma");
        }
        return Ok(());
    };
    print_resolved(&resolved, &reg_path, json)
}

fn run_vincular(cwd: &Path, data_dir: &Path, confirmar: bool, json: bool) -> Result<()> {
    octryx_client::settings::require_human()?;

    let reg_path = registry_path(data_dir);
    let Some(current) = resolve_project(cwd, data_dir)? else {
        bail!("octryx/projeto.toml não encontrado em {}", cwd.display());
    };
    if current.managed_worktree {
        bail!(
            "worktree gerenciado em {} não pode ser vinculado como pasta de projeto",
            current.workdir.display()
        );
    }

    if !confirmar {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            bail!(
                "octryx projeto vincular exige --confirmar ou confirmação interativa em terminal"
            );
        }
        match &current.status {
            BindingStatus::PendingConfirmation { linked_dirs } => {
                eprintln!("o projeto '{}' já está vinculado a:", current.id);
                for dir in linked_dirs {
                    eprintln!("  - {}", dir.display());
                }
                eprint!(
                    "Confirmar vínculo adicional da pasta '{}' ao projeto '{}'? [s/N] ",
                    current.workdir.display(),
                    current.id
                );
            }
            BindingStatus::Linked => {
                if json {
                    return print_resolved(&current, &reg_path, true);
                }
                println!(
                    "pasta '{}' já está vinculada ao projeto '{}'",
                    current.workdir.display(),
                    current.id
                );
                return Ok(());
            }
            BindingStatus::Unbound | BindingStatus::ManagedWorktree => {
                eprint!(
                    "Vincular a pasta '{}' ao projeto '{}'? [s/N] ",
                    current.workdir.display(),
                    current.id
                );
            }
        }
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().read_line(&mut answer)?;
        if !matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "s" | "sim" | "y" | "yes"
        ) {
            eprintln!("operação cancelada");
            return Ok(());
        }
    }

    let bound = bind_project_confirmed(cwd, data_dir)?;
    print_resolved(&bound, &reg_path, json)
}

fn status_code(status: &BindingStatus) -> &'static str {
    match status {
        BindingStatus::Linked => "linked",
        BindingStatus::Unbound => "unbound",
        BindingStatus::PendingConfirmation { .. } => "pending_confirmation",
        BindingStatus::ManagedWorktree => "managed_worktree",
    }
}

fn status_label(status: &BindingStatus) -> &'static str {
    match status {
        BindingStatus::Linked => "vinculado",
        BindingStatus::Unbound => "não vinculado",
        BindingStatus::PendingConfirmation { .. } => "pendente de confirmação",
        BindingStatus::ManagedWorktree => "worktree gerenciado",
    }
}

fn print_resolved(resolved: &ResolvedProject, reg_path: &Path, json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "project_id": resolved.id,
                "status": status_code(&resolved.status),
                "workdir": resolved.workdir,
                "managed_worktree": resolved.managed_worktree,
                "linked_dirs": resolved.linked_dirs,
                "registry_path": reg_path,
            }))?
        );
        return Ok(());
    }

    println!("projeto: {}", resolved.id);
    println!("estado: {}", status_label(&resolved.status));
    println!("pasta: {}", resolved.workdir.display());
    if resolved.managed_worktree {
        println!("worktree gerenciado: sim (não conta como segunda pasta)");
    }
    if resolved.linked_dirs.is_empty() {
        println!("pastas vinculadas: nenhuma");
    } else {
        println!("pastas vinculadas:");
        for dir in &resolved.linked_dirs {
            println!("  - {}", dir.display());
        }
    }
    if matches!(resolved.status, BindingStatus::PendingConfirmation { .. }) {
        println!("confirme com: octryx projeto vincular --confirmar");
    }
    Ok(())
}

//! Binário `octryxd` em primeiro plano.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
use octryxd::{DaemonConfig, default_data_dir, start_daemon};
use tokio::signal::unix::{SignalKind, signal};

#[derive(Debug, Parser)]
#[command(name = "octryxd", version, about = "Daemon determinístico do Octryx")]
struct Cli {
    /// Diretório de dados do daemon (banco SQLite, socket e lock).
    #[arg(long, env = "OCTRYX_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Apaga e reconstrói todas as projeções a partir do log de eventos antes de abrir a API.
    #[arg(long)]
    rebuild_projections: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    // A mesma instalação pode servir a vários diretórios de dados.
    let executable = std::env::current_exe()?.canonicalize()?;
    let _release_guard = if executable.with_file_name(".octryx-release").try_exists()? {
        let file = std::fs::File::open(&executable)?;
        file.try_lock_shared()
            .context("atualização do Octryx em andamento")?;
        anyhow::ensure!(
            !executable.with_file_name(".octryx-pending").try_exists()?,
            "troca pendente, aguarde a atualização ou execute octryx rollback"
        );
        Some(file)
    } else {
        None
    };
    let data_dir = match cli.data_dir {
        Some(dir) => dir,
        None => default_data_dir()?,
    };

    let mut handle = start_daemon(DaemonConfig {
        data_dir: data_dir.clone(),
        rebuild_projections: cli.rebuild_projections,
    })
    .await?;

    tracing::info!(
        socket = %handle.socket_path().display(),
        data_dir = %data_dir.display(),
        "octryxd pronto"
    );

    let mut sigterm = signal(SignalKind::terminate())?;
    tokio::select! {
        result=handle.finished()=>return result,
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("SIGINT recebido, encerrando octryxd");
        }
        _ = sigterm.recv() => {
            tracing::info!("SIGTERM recebido, encerrando octryxd");
        }
    }

    handle.shutdown().await?;
    Ok(())
}

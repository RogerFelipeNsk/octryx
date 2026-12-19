use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use pty_lab::script::parse_script;
use pty_lab::timeline::compact_timestamp;
use pty_lab::{run_probe, ProbeConfig};

#[derive(Debug, Parser)]
#[command(
    name = "pty-probe",
    about = "Ferramenta de laboratório para spawn, inspeção de tela e roteiros em PTY"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Executa um comando num PTY aplicando um roteiro opcional
    Run(RunArgs),
}

#[derive(Debug, Args)]
struct RunArgs {
    /// Largura do PTY em colunas
    #[arg(long, default_value_t = 120)]
    cols: u16,

    /// Altura do PTY em linhas
    #[arg(long, default_value_t = 40)]
    rows: u16,

    /// Diretório de saída (padrão: spikes/pty-lab/out/<timestamp>/)
    #[arg(long)]
    out: Option<PathBuf>,

    /// Arquivo de roteiro com passos
    #[arg(long)]
    script: Option<PathBuf>,

    /// Comando e argumentos a executar no PTY (após --)
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    target: Vec<String>,
}

fn default_out_dir() -> PathBuf {
    let ts = compact_timestamp();
    if std::path::Path::new("spikes/pty-lab").is_dir() {
        PathBuf::from("spikes/pty-lab/out").join(ts)
    } else if std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n == "pty-lab"))
        .unwrap_or(false)
    {
        PathBuf::from("out").join(ts)
    } else {
        PathBuf::from("spikes/pty-lab/out").join(ts)
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Commands::Run(args) => run_cmd(args),
    }
}

fn run_cmd(args: RunArgs) -> ExitCode {
    if args.cols == 0 || args.rows == 0 {
        eprintln!("erro: --cols e --rows devem ser maiores que zero");
        return ExitCode::from(2);
    }

    let steps = match &args.script {
        Some(path) => {
            let content = match fs::read_to_string(path) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("erro ao ler roteiro '{}': {err}", path.display());
                    return ExitCode::from(2);
                }
            };
            match parse_script(&content) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("erro de sintaxe em '{}': {err}", path.display());
                    return ExitCode::from(2);
                }
            }
        }
        None => Vec::new(),
    };

    let out_dir = args.out.unwrap_or_else(default_out_dir);

    let (command, cmd_args) = match args.target.split_first() {
        Some((cmd, rest)) => (cmd.clone(), rest.to_vec()),
        None => {
            eprintln!("erro: comando não informado após --");
            return ExitCode::from(2);
        }
    };

    let config = ProbeConfig {
        cols: args.cols,
        rows: args.rows,
        out_dir,
        command,
        args: cmd_args,
        steps,
        cwd: None,
    };

    match run_probe(config) {
        Ok(summary) => {
            println!(
                "pty-probe concluído: {} passo(s), exit_code={:?}, out={}",
                summary.steps_executed,
                summary.exit_code,
                summary.out_dir.display()
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

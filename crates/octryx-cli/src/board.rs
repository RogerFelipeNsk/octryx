use anyhow::{Result, ensure};
use octryx_client::board::{self, Action, Fields, Mapping, Request};
use std::path::Path;

#[derive(Debug, clap::Args)]
pub struct Args {
    #[arg(long, global = true, default_value = "local")]
    provedor: String,
    /// Revisão local exibida por listar. Obrigatória para alterar dados.
    #[arg(long, global = true)]
    versao: Option<u64>,
    #[command(subcommand)]
    command: Cmd,
}
#[derive(Debug, clap::Subcommand)]
enum Cmd {
    Listar,
    /// Cifra rascunhos locais com uma chave no cofre do sistema.
    Proteger,
    /// Expira cópias sincronizadas ao acessar o cache após 1 a 365 dias.
    Retencao {
        dias: u16,
    },
    /// Vincula o board por IDs usando --provedor NOME.
    Conectar {
        #[arg(long)]
        board: String,
        #[arg(long)]
        grupo: String,
        #[arg(long, default_value = "")]
        descricao: String,
        #[arg(long, default_value = "")]
        aceite: String,
        #[arg(long, default_value = "")]
        responsavel: String,
        #[arg(long, default_value = "")]
        status: String,
    },
    Sincronizar,
    Importar {
        id: String,
    },
    /// Cria ou substitui os campos do rascunho com JSON lido da entrada padrão.
    Salvar {
        #[arg(long)]
        id: Option<String>,
    },
    Iniciar {
        id: String,
    },
    Escrita {
        #[arg(value_parser=["ativar","desativar"])]
        modo: String,
    },
    Previa {
        id: String,
        status: String,
    },
    Publicar {
        id: String,
        status: String,
        #[arg(long)]
        confirmar: String,
    },
    Reconciliar,
    /// Após sincronizar, encerrar uma divergência sem reenviar.
    ManterRemoto {
        revisao: String,
    },
    /// Prévia do contrato para a run. Repita com --confirmar HASH para criar a tarefa no daemon.
    Delegar {
        id: String,
        #[arg(long)]
        run: String,
        /// Identificador da entrega no projeto, compartilhado entre execuções.
        #[arg(long)]
        entrega: Option<String>,
        #[arg(long, required = true)]
        permitir: Vec<String>,
        #[arg(long)]
        depende: Vec<String>,
        #[arg(long)]
        recurso: Vec<String>,
        /// Comando local autorizado pelo operador. Repita para incluir mais checks.
        #[arg(long, required = true)]
        check: Vec<String>,
        #[arg(long)]
        confirmar: Option<String>,
    },
}
pub async fn run(args: Args, data: &Path, json: bool) -> Result<()> {
    use Cmd::*;
    let operation = match args.command {
        Delegar {
            id,
            run,
            entrega,
            permitir,
            depende,
            recurso,
            check,
            confirmar,
        } => {
            let root = super::prepare::root()?;
            let result = board::handoff(
                &root,
                data,
                board::Handoff {
                    provider: args.provedor,
                    id,
                    run,
                    delivery_id: entrega,
                    paths: permitir,
                    depends_on: depende,
                    resources: recurso,
                    checks: check,
                    version: args.versao,
                    confirmation: confirmar,
                },
            )
            .await?;
            println!("{}", serde_json::to_string(&result)?);
            return Ok(());
        }
        Listar => Action::Show,
        Proteger => Action::Protect,
        Retencao { dias } => Action::Retention { days: dias },
        Conectar {
            board,
            grupo,
            descricao,
            aceite,
            responsavel,
            status,
        } => Action::Connect {
            mapping: Mapping {
                board,
                group: grupo,
                description: descricao,
                acceptance: aceite,
                owner: responsavel,
                status,
            },
        },
        Sincronizar => Action::Sync,
        Importar { id } => Action::Import { id },
        Salvar { id } => {
            use std::io::Read;
            let mut bytes = vec![];
            std::io::stdin().take(64001).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 64000, "entrada muito grande");
            Action::Save {
                id,
                fields: serde_json::from_slice::<Fields>(&bytes)?,
            }
        }
        Iniciar { id } => Action::Start { id },
        Escrita { modo } => Action::Enable {
            write: modo == "ativar",
        },
        Previa { id, status } => Action::Preview { id, status },
        Publicar {
            id,
            status,
            confirmar,
        } => Action::Publish {
            id,
            status,
            confirmation: confirmar,
        },
        ManterRemoto { revisao } => Action::KeepRemote { revision: revisao },
        Reconciliar => Action::Reconcile,
    };
    let version = args.versao;
    ensure!(
        matches!(operation, Action::Show) || version.is_some(),
        "consulte board listar e informe --versao N"
    );
    let out = board::run(
        &super::prepare::root()?,
        data,
        Request {
            provider: args.provedor,
            version,
            operation,
        },
    )?;
    if json {
        println!("{}", serde_json::to_string(&out)?)
    } else {
        println!("{}", serde_json::to_string_pretty(&out)?)
    }
    Ok(())
}

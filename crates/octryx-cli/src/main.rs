//! CLI `octryx` para inspecionar e operar o daemon `octryxd`.

mod attach;
mod board;
mod clean;
mod client;
mod doctor;
mod launcher;
mod mcp;
mod monitor;
mod prefix;
mod prepare;
mod project;
mod raw;
mod runtime;
mod sandbox_setup;
mod setup;
mod shell_init;
mod stop;
mod term;
mod undo;
mod update;
mod vault;
mod workspace;

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use octryx_adapters::{
    CLAUDE_READ_GUARD_EVENT, HookOutput, adapter_for_harness, claude_read_guard,
};
use octryx_client::list_runs;
use octryx_core::api::{
    ApprovalDecideParams, ApprovalListResult, ApprovalRequest, HookReportParams, HookReportResult,
    METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_HOOK_REPORT, METHOD_RUN_END,
    METHOD_RUN_PAUSE, METHOD_SESSION_GET, METHOD_SESSION_KILL, METHOD_SESSION_LIST,
    METHOD_SESSION_SPAWN, METHOD_SYSTEM_STOP_ALL, METHOD_TASK_SIGNAL, PauseReason, RunInfo,
    RunPauseParams, RunRef, RunStatus, SESSION_TOKEN_ENV, SessionInfo, SessionKillParams,
    SessionListParams, SessionRef, SessionSpawnParams, SessionSpawnResult, SystemPingResult,
    TaskChecksPayload, TaskSignal, TaskSignalParams, TaskSignalResult, TaskVerdictPayload,
};
use octryx_core::{
    Event, OctryxConfig, RunId, SessionId, SessionRole, Task, TaskId, TaskState, TaskStatus,
};
use serde_json::Value;

use crate::client::{ControlClient, resolve_data_dir};

const HOOK_DEADLINE: Duration = Duration::from_millis(1500);

#[derive(Debug, Parser)]
#[command(
    name = "octryx",
    version,
    about = "CLI do runtime Octryx para controlar tasks e acompanhar eventos",
    allow_external_subcommands = true
)]
struct Cli {
    /// Diretório de dados do daemon octryxd.
    #[arg(long, global = true, env = "OCTRYX_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// Emite saída estruturada em JSON (ou NDJSON no `events tail`).
    #[arg(long, global = true)]
    json: bool,

    /// Abre o lead sem o sandbox de sistema do Octryx.
    #[arg(long)]
    no_sandbox: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Reconecta ou retoma uma run desta pasta. Com --with, opções seguintes pertencem ao lead.
    Continue {
        /// ID da run (opcional se houver uma única candidata).
        run: Option<String>,
        /// Perfil e opções do cliente. Exemplo: --with codex --yolo
        #[arg(long,num_args=1..,allow_hyphen_values=true,value_name="PERFIL E OPÇÕES")]
        with: Vec<String>,
    },
    /// Descobre repositórios e abre um projeto do workspace.
    Workspace {
        #[command(subcommand)]
        action: workspace::Action,
    },
    /// Consulta ou vincula a identidade do projeto em `octryx/projeto.toml`.
    Projeto {
        #[command(subcommand)]
        action: project::Action,
    },
    /// Consulta ou instala a última versão estável verificada.
    Update {
        /// Consulta a versão sem instalar.
        #[arg(long)]
        check: bool,
    },
    /// Restaura o conjunto de binários anterior.
    Rollback,
    /// Autoriza a integração GitHub para um lead ativo ou revoga com off.
    Github {
        /// Identificador da sessão do lead.
        session_id: String,
        /// Dono/repositório do origin no github.com, ou off.
        repo: String,
    },
    /// Diagnostica o projeto e a equipe sem executar comandos do repositório.
    Preparar(prepare::Args),
    /// Gerencia tarefas locais e sincroniza o board do conector selecionado.
    Board(board::Args),
    /// Guarda, confere ou revoga uma credencial por projeto e perfil.
    Cofre(vault::Args),
    /// Busca seções ou símbolos nas fontes escolhidas pelo operador.
    Contexto(prepare::Search),
    /// Mede consumo local do Codex e compara ondas (requer Python 3).
    #[command(disable_help_flag = true)]
    Consumo {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<std::ffi::OsString>,
    },
    /// Configura os perfis e os limites do usuário ou projeto, sem abrir clientes.
    Setup(setup::Args),
    /// Consulta a configuração efetiva e a origem de cada campo.
    Config {
        #[command(subcommand)]
        action: setup::ConfigAction,
    },
    /// Configura e verifica o sandbox.
    Sandbox(sandbox_setup::Args),
    /// Cria `octryx.toml` no diretório atual com a configuração padrão (§17).
    Init {
        /// Sobrescreve `octryx.toml` caso já exista.
        #[arg(long)]
        force: bool,
    },
    /// Verifica a saúde do daemon `octryxd`.
    Status,
    /// Diagnostica harnesses, hooks, notificações e o daemon sem alterar configurações.
    Doctor {
        #[command(subcommand)]
        action: Option<DoctorAction>,
        /// Localiza os clientes no PATH sem executar seus binários para consultar versões.
        #[arg(long)]
        no_harness_exec: bool,
        /// Inclui verificações `ok` de hooks e binários duplicados na tabela.
        #[arg(long)]
        verbose: bool,
    },
    /// Lista ou remove worktrees gerenciados antigos com segurança.
    Clean {
        /// Simula a limpeza sem remover nada (padrão quando `--apply` não é informado).
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        /// Remove apenas os worktrees liberados após confirmação.
        #[arg(long)]
        apply: bool,
        /// Dispensa a confirmação no terminal ao usar `--apply`.
        #[arg(long)]
        yes: bool,
    },
    /// Lista ou restaura os pontos de retorno (`refs/octryx/undo/`), só com git.
    Undo {
        /// Ponto `<sessão>/<n>`. Sem ele, lista os pontos do repositório.
        target: Option<String>,
        /// Caminhos a restaurar (padrão: tudo o que mudou).
        #[arg(requires = "target")]
        paths: Vec<String>,
        /// Restaura de fato; sem isso só mostra o que mudaria.
        #[arg(long, requires = "target")]
        apply: bool,
        /// Aplica no worktree atual, não no de origem do ponto (obrigatório em ponto sem origem).
        #[arg(long, requires = "target")]
        here: bool,
    },
    /// Consulta ou aplica a política da run.
    Policy {
        #[command(subcommand)]
        action: PolicyAction,
    },
    /// Operações sobre tasks.
    Task(TaskCmd),
    /// Consulta e assinatura do log de eventos.
    Events(EventsCmd),
    /// Sobe uma sessão de agente.
    Spawn {
        /// Perfil (`claude`, `codex`, `agy`, `cursor` ou outro do `octryx.toml`).
        profile: String,
        /// Papel da sessão.
        #[arg(long, value_parser = parse_role, default_value = "worker")]
        role: SessionRole,
        /// Diretório de trabalho (padrão: diretório atual).
        #[arg(long)]
        workdir: Option<PathBuf>,
        /// Task atendida, quando houver.
        #[arg(long)]
        task: Option<String>,
        /// Worktree gerenciado pelo Octryx (D27 / H2).
        #[arg(long)]
        managed_worktree: bool,
        /// Abre o lead sem o sandbox de sistema do Octryx (só com `--role lead`).
        #[arg(long)]
        no_sandbox: bool,
        /// Argumentos extras repassados ao harness (depois de `--`).
        #[arg(last = true)]
        extra_args: Vec<String>,
    },
    /// Lista sessões, ou `show <id>` para detalhes.
    Sessions {
        /// Incluir sessões encerradas.
        #[arg(long)]
        all: bool,
        #[command(subcommand)]
        action: Option<SessionsAction>,
    },
    /// Encerra uma sessão.
    Kill {
        /// Id da sessão.
        id: String,
        /// Prazo entre SIGTERM e SIGKILL, em ms.
        #[arg(long)]
        grace_ms: Option<u64>,
    },
    /// Conecta este terminal ao PTY de uma sessão.
    Attach {
        /// Resolve o lead atual pelo ID da run, sem criar outra sessão.
        #[arg(long)]
        run: bool,
        /// Id da sessão ou, com --run, da run.
        id: String,
    },
    /// Imprime funções de shell que transformam `claude --octryx` em `octryx claude`.
    ShellInit {
        /// zsh, bash ou fish (padrão: o basename de `$SHELL`).
        shell: Option<String>,
    },
    /// Servidor MCP do Octryx (JSON-RPC 2.0 sobre stdio). Não sobe o daemon.
    Mcp {
        /// Argumentos ignorados (o harness pode passar extras).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        rest: Vec<String>,
    },
    /// `octryx <perfil> [args do harness…]` (launcher).
    #[command(external_subcommand)]
    Launch(Vec<String>),
    /// Repassa um evento de hook do harness. Pré-execução nega em caso de erro.
    Hook {
        /// Prazo da chamada ao daemon em segundos.
        #[arg(long)]
        deadline_secs: Option<u64>,
        /// Harness (`claude-code`, `codex`, `antigravity`).
        harness: String,
        /// Nome do evento (`Stop`, `notify`…).
        event: String,
        /// JSON do `notify` do Codex, quando for o caso.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
    },
    /// Sinaliza entrega/progresso/bloqueio da task da sessão (hook `post-commit`). Sempre sai 0.
    Signal {
        /// submitted, progress ou blocked.
        kind: SignalKind,
        /// Hash do commit (`submitted`). Sem este flag, usa `git rev-parse HEAD`.
        #[arg(long)]
        commit: Option<String>,
        /// Nota (`progress`), motivo (`blocked`) ou resumo (`submitted`).
        #[arg(long)]
        note: Option<String>,
    },
    /// Kill switch: encerra todas as sessões e o daemon, que sobe de novo sob demanda.
    Stop {
        /// Encerra todas as sessões (obrigatório).
        #[arg(long)]
        all: bool,
    },
    /// Central de acompanhamento com aprovações e acesso aos terminais.
    Monitor {
        /// Toca o sinal do terminal ao surgir uma pendência.
        #[arg(long)]
        bell: bool,
        /// Exibe uma única atualização, como em --json ou saída redirecionada.
        #[arg(long)]
        once: bool,
    },
    /// Lista as runs conhecidas.
    Runs {
        #[command(subcommand)]
        action: Option<RunsAction>,
        /// Inclui runs encerradas.
        #[arg(long)]
        all: bool,
    },
    /// Pausa uma run (`UserPause`).
    Pause {
        /// Id da run. Sem id, a run ativa deste diretório.
        run: Option<String>,
    },
    /// Encerra uma run sem intenção de retomar.
    End {
        /// Id da run.
        run: String,
    },
    /// Lista os pedidos de aprovação pendentes.
    Approvals,
    /// Aprova um pedido pendente.
    Approve {
        /// Id do pedido.
        id: String,
        /// Observação repassada ao agente.
        #[arg(long)]
        note: Option<String>,
    },
    /// Nega um pedido pendente.
    Deny {
        /// Id do pedido.
        id: String,
        /// Motivo da negação, repassado ao agente.
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SignalKind {
    Submitted,
    Progress,
    Blocked,
}

#[derive(Debug, Subcommand)]
enum SessionsAction {
    /// Métricas de atividade e tráfego em JSON.
    Metrics { id: String },
    /// Registra contadores cumulativos do cliente em JSON pela entrada padrão.
    Usage { id: String },
    /// Detalhes de uma sessão.
    Show {
        /// Id da sessão.
        id: String,
    },
}

#[derive(Debug, Args)]
struct TaskCmd {
    #[command(subcommand)]
    action: TaskSubcommand,
}

#[derive(Debug, Subcommand)]
enum TaskSubcommand {
    /// Simula a próxima onda e apresenta reservas e evidências por revisão.
    Plano {
        run: String,
        /// Inclui todas as execuções dessa entrega no projeto da run.
        #[arg(long)]
        entrega: Option<String>,
    },
    /// Cria uma task a partir de um arquivo JSON de contrato.
    Create {
        /// Caminho do arquivo JSON da task.
        #[arg(short = 'f', long = "file")]
        file: PathBuf,
    },
    /// Atribui uma task existente a um agente.
    Assign {
        /// Identificador da task.
        id: String,
        /// Identificador do agente responsável.
        agent: String,
    },
    /// Cancela uma task (como ator `human`).
    Cancel {
        /// Identificador da task.
        id: String,
        /// Motivo opcional do cancelamento.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Reabre uma task escalada ou bloqueada (como ator `human`).
    Resume {
        /// Identificador da task.
        id: String,
        /// Motivo da retomada.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Exibe o estado atual projetado de uma task.
    Status {
        /// Identificador da task.
        id: String,
    },
    /// Exibe rodada, últimos checks e vereditos de uma task.
    Show {
        /// Identificador da task.
        id: String,
    },
}

#[derive(Debug, Args)]
struct EventsCmd {
    #[command(subcommand)]
    action: EventsSubcommand,
}

#[derive(Debug, Subcommand)]
enum RunsAction {
    /// Resume sessões, tempos e entregas sem exibir conteúdo da run.
    Inspect { run: String },
}

#[derive(Debug, Subcommand)]
enum DoctorAction {
    /// Verifica sessões, esperas, autenticação, espaço e compatibilidade.
    Runtime,
    /// Resume sinais de permissão recentes sem expor comandos.
    Permissions,
}

#[derive(Debug, Subcommand)]
enum EventsSubcommand {
    /// Acompanha eventos ao vivo via assinatura (uma linha por evento).
    Tail {
        /// Filtro de subject (`*` e `>`).
        #[arg(long, default_value = ">")]
        filter: String,
        /// Sequência inicial para backfill opcional.
        #[arg(long)]
        from: Option<u64>,
    },
    /// Lista eventos persistidos no log de forma paginada.
    List {
        /// Filtro de subject (`*` e `>`).
        #[arg(long, default_value = ">")]
        filter: String,
        /// Sequência inicial (padrão: início do log).
        #[arg(long)]
        from: Option<u64>,
        /// Quantidade máxima de eventos retornados.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
}

#[derive(Debug, Subcommand)]
enum PolicyAction {
    /// Mostra mudanças protegidas.
    Show {
        #[arg(long)]
        run: Option<String>,
    },
    /// Aplica mudanças para sessões futuras.
    Apply {
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        yes: bool,
    },
}

// Incorporar apenas programas fixos. -I exclui o projeto e o PYTHONPATH.
fn local_python(
    name: &'static str,
    script: &'static str,
    args: Vec<std::ffi::OsString>,
) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let program = format!("import sys; sys.argv[0] = 'octryx {name}'\n{script}");
    let err = std::process::Command::new("python3")
        .args(["-I", "-B", "-c", &program])
        .args(args)
        .exec();
    Err(err).with_context(|| format!("octryx {name} requer python3 no PATH"))
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args_os().len() == 1 && io::stdin().is_terminal() && io::stderr().is_terminal() {
        let cfg = launcher::load_workdir_config(&std::env::current_dir()?)?;
        if let Some(role) = cfg.roles.lead {
            let profile = cfg
                .agents
                .get(&role.profile)
                .context("perfil de [roles.lead] não encontrado")?;
            // O arquivo do projeto pode vir de um repositório que o usuário acaba de clonar.
            eprint!(
                "Abrir o lead {:?} (comando {:?}) definido na configuração efetiva? [s/N] ",
                role.profile, profile.command
            );
            io::stderr().flush()?;
            let mut answer = String::new();
            io::stdin().read_line(&mut answer)?;
            if matches!(
                answer.trim().to_ascii_lowercase().as_str(),
                "s" | "sim" | "y" | "yes"
            ) {
                let data_dir = std::env::var_os("OCTRYX_DATA_DIR").map(PathBuf::from);
                return launcher::run(data_dir, vec![role.profile], false).await;
            }
            return Ok(());
        }
        if setup::offer_first_run()? {
            let data_dir = std::env::var_os("OCTRYX_DATA_DIR").map(PathBuf::from);
            return setup::run(setup::Args::default(), data_dir, false).await;
        }
    }
    let cli = Cli::parse();
    if cli.no_sandbox && !matches!(cli.command, Commands::Launch(_) | Commands::Spawn { .. }) {
        bail!(
            "--no-sandbox só pode ser usado ao abrir um lead (octryx <perfil> ou octryx spawn --role lead)"
        );
    }
    match cli.command {
        Commands::Monitor { once, bell } => {
            return monitor::run(&resolve_data_dir(cli.data_dir)?, once, cli.json, bell).await;
        }
        Commands::Continue { run, with } => return runtime::resume(cli.data_dir, run, with).await,
        Commands::Doctor {
            action: Some(DoctorAction::Runtime),
            no_harness_exec,
            ..
        } => return runtime::doctor(cli.data_dir, cli.json, no_harness_exec).await,
        Commands::Workspace { action } => {
            return workspace::run(action, cli.data_dir.as_deref(), cli.json);
        }
        Commands::Projeto { action } => {
            return project::run(action, cli.data_dir, cli.json);
        }
        Commands::Update { check } => {
            return update::run(cli.data_dir, cli.json, check, false).await;
        }
        Commands::Rollback => return update::run(cli.data_dir, cli.json, false, true).await,
        Commands::Board(args) => {
            return board::run(args, &resolve_data_dir(cli.data_dir)?, cli.json).await;
        }
        Commands::Preparar(args) => return prepare::run(args, cli.json),
        Commands::Cofre(args) => return vault::run(args, cli.json),
        Commands::Contexto(args) => return prepare::search(args),
        Commands::Consumo { args } => {
            return local_python("consumo", include_str!("../../../scripts/consumo.py"), args);
        }
        Commands::Setup(args) => return setup::run(args, cli.data_dir, cli.json).await,
        Commands::Config {
            action: setup::ConfigAction::Show,
        } => return setup::show(cli.json),
        Commands::Sandbox(args) => return sandbox_setup::run(args, cli.data_dir).await,
        Commands::Init { force } => return run_init(force, cli.json),
        Commands::Hook {
            deadline_secs,
            harness,
            event,
            rest,
        } => return run_hook(cli.data_dir, cli.json, harness, event, rest, deadline_secs).await,
        Commands::Signal { kind, commit, note } => {
            return run_signal(cli.data_dir, cli.json, kind, commit, note).await;
        }
        Commands::ShellInit { shell } => return crate::shell_init::run(shell),
        Commands::Undo {
            target,
            paths,
            apply,
            here,
        } => return crate::undo::run(target, paths, apply, here, cli.json),
        Commands::Mcp { .. } => return run_mcp(cli.data_dir).await,
        Commands::Doctor {
            action: Some(DoctorAction::Permissions),
            ..
        } => return doctor::permissions(cli.data_dir, cli.json).await,
        Commands::Doctor {
            action: None,
            verbose,
            no_harness_exec,
        } => {
            let exit_code = doctor::run(cli.data_dir, cli.json, verbose, no_harness_exec).await?;
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
            return Ok(());
        }
        Commands::Launch(args) => {
            return crate::launcher::run(cli.data_dir, args, cli.no_sandbox).await;
        }
        Commands::Spawn {
            role, no_sandbox, ..
        } if (cli.no_sandbox || no_sandbox) && role != SessionRole::Lead => {
            bail!("--no-sandbox só é permitido com --role lead");
        }
        _ => {}
    }

    let data_dir = resolve_data_dir(cli.data_dir)?;
    let mut client = ControlClient::connect(&data_dir).await?;

    match cli.command {
        Commands::Monitor { .. }
        | Commands::Continue { .. }
        | Commands::Workspace { .. }
        | Commands::Projeto { .. }
        | Commands::Update { .. }
        | Commands::Rollback
        | Commands::Board(_)
        | Commands::Preparar(_)
        | Commands::Cofre(_)
        | Commands::Contexto(_)
        | Commands::Consumo { .. }
        | Commands::Setup(_)
        | Commands::Config { .. }
        | Commands::Sandbox(_)
        | Commands::Init { .. }
        | Commands::Hook { .. }
        | Commands::Signal { .. }
        | Commands::ShellInit { .. }
        | Commands::Mcp { .. }
        | Commands::Doctor { .. }
        | Commands::Undo { .. }
        | Commands::Launch(_) => {
            unreachable!("tratado antes da conexão com o daemon")
        }
        Commands::Policy { action } => {
            let (run, aplicar, yes) = match action {
                PolicyAction::Show { run } => (run, false, false),
                PolicyAction::Apply { run, yes } => (run, true, yes),
            };
            let run = if let Some(run) = run {
                run
            } else {
                let cwd = std::env::current_dir()?.canonicalize()?;
                let runs: Vec<_> = list_runs(&mut client)
                    .await?
                    .into_iter()
                    .filter(|r| matches!(r.status, RunStatus::Active | RunStatus::Paused))
                    .filter(|r| r.workdir.canonicalize().is_ok_and(|p| p == cwd))
                    .collect();
                if runs.len() != 1 {
                    for run in &runs {
                        eprintln!("{}", run.run_id);
                    }
                    anyhow::bail!("selecione uma run com --run");
                }
                runs[0].run_id.to_string()
            };
            let params = serde_json::json!({"run_id":run});
            let diff = client.call("policy.show", params.clone()).await?;
            let mudancas = diff["diferencas"].as_array().cloned().unwrap_or_default();
            if cli.json && !aplicar {
                println!("{}", serde_json::to_string_pretty(&diff)?);
            } else if mudancas.is_empty() {
                println!("run {run}: nenhuma mudança na política");
            } else {
                println!("run {run}:");
                for mudanca in &mudancas {
                    let chave = mudanca["chave"].as_str().unwrap_or_default();
                    if chave == "playbook" {
                        println!(
                            "playbook: {}",
                            mudanca["depois"].as_str().unwrap_or_default()
                        );
                    } else {
                        println!(
                            "{chave}\n  antes:  {}\n  depois: {}",
                            mudanca["antes"], mudanca["depois"]
                        );
                    }
                }
            }
            if aplicar && !mudancas.is_empty() {
                if !yes {
                    eprint!("Aplicar para sessões futuras? [s/N] ");
                    io::stderr().flush()?;
                    let mut resposta = String::new();
                    io::stdin().read_line(&mut resposta)?;
                    if !resposta.trim().eq_ignore_ascii_case("s") {
                        return Ok(());
                    }
                }
                let params =
                    serde_json::json!({"run_id":run, "diferencas_esperadas":diff["diferencas"]});
                client.call("policy.apply", params).await?;
                println!(
                    "Política aplicada. Vale para sessões abertas daqui em diante; as abertas seguem com a anterior."
                );
            }
        }
        Commands::Clean {
            dry_run,
            apply,
            yes,
        } => {
            crate::clean::run(&mut client, dry_run, apply, yes, cli.json).await?;
        }
        Commands::Status => {
            let res = client.call("system.ping", Value::Null).await?;
            let status: SystemPingResult = serde_json::from_value(res)?;
            update::diagnose(&status.version);
            let workspace =
                octryx_core::workspace::Workspace::configured(&std::env::current_dir()?)
                    .map_err(anyhow::Error::msg)?;
            if cli.json {
                let mut value = serde_json::to_value(&status)?;
                if let Some(ws) = workspace {
                    value["project"] = serde_json::json!(ws.selected);
                }
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                if let Some(ws) = workspace {
                    println!("projeto: {}", ws.selected.as_deref().unwrap_or("nenhum"));
                }
                println!(
                    "octryxd v{} ativo (pid: {}, uptime: {}ms, data_dir: {})",
                    status.version,
                    status.pid,
                    status.uptime_ms,
                    status.data_dir.display()
                );
            }
        }
        Commands::Task(task_cmd) => match task_cmd.action {
            TaskSubcommand::Plano { run, entrega } => {
                let value =
                    octryx_client::delivery_plan(&mut client, &run, entrega.as_deref()).await?;
                println!("{}", serde_json::to_string_pretty(&value)?);
            }
            TaskSubcommand::Create { file } => {
                let raw = fs::read_to_string(&file).with_context(|| {
                    format!("falha ao ler arquivo de task '{}'", file.display())
                })?;
                let mut task: Value = serde_json::from_str(&raw)
                    .with_context(|| format!("JSON inválido em '{}'", file.display()))?;
                let cwd = std::env::current_dir()?;
                if let Some(ws) = octryx_core::workspace::Workspace::configured(&cwd)
                    .map_err(anyhow::Error::msg)?
                {
                    let project = ws.current().map_err(anyhow::Error::msg)?;
                    let runs = list_runs(&mut client).await?;
                    let run = if let Some(id) = task["run_id"].as_str() {
                        let id = RunId::new(id)?;
                        if !runs.iter().any(|r| {
                            r.run_id == id
                                && r.status == RunStatus::Active
                                && launcher::same_workdir(&r.workdir, &cwd)
                        }) {
                            bail!("execução fora do projeto selecionado");
                        }
                        id
                    } else {
                        launcher::pick_single_status(&runs, &cwd, RunStatus::Active)?
                    };
                    let obj = task.as_object_mut().context("contrato inválido")?;
                    if obj
                        .get("repo")
                        .is_some_and(|v| v != "." && v != &project.id)
                    {
                        bail!("projeto divergente do workspace");
                    }
                    obj.insert("repo".into(), project.id.clone().into());
                    obj.insert("run_id".into(), run.to_string().into());
                    obj.entry("base_ref")
                        .or_insert_with(|| project.base.clone().into());
                }
                // Só confere o contrato: o daemon recebe o JSON como está no arquivo, porque
                // `base_ref` omitido e `"main"` explícito têm efeitos diferentes.
                serde_json::from_value::<Task>(task.clone())
                    .with_context(|| format!("contrato inválido em '{}'", file.display()))?;
                let res = client
                    .call("task.create", serde_json::json!({ "task": task }))
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let id = res.get("task_id").and_then(Value::as_str).unwrap_or("?");
                    let seq = res.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    println!("task {id} criada (seq={seq})");
                }
            }
            TaskSubcommand::Assign { id, agent } => {
                let res = client
                    .call(
                        "task.assign",
                        serde_json::json!({ "task_id": id, "assignee": agent }),
                    )
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let rev = res.get("revision").and_then(Value::as_u64).unwrap_or(0);
                    let seq = res.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    println!("task {id} atribuída a {agent} (revision={rev}, seq={seq})");
                }
            }
            TaskSubcommand::Cancel { id, reason } => {
                let res = client
                    .call(
                        "task.cancel",
                        serde_json::json!({ "task_id": id, "reason": reason }),
                    )
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let rev = res.get("revision").and_then(Value::as_u64).unwrap_or(0);
                    let seq = res.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    println!("task {id} cancelada (revision={rev}, seq={seq})");
                }
            }
            TaskSubcommand::Resume { id, reason } => {
                let res = client
                    .call(
                        "task.resume",
                        serde_json::json!({"task_id": id, "reason": reason}),
                    )
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let rev = res.get("revision").and_then(Value::as_u64).unwrap_or(0);
                    let seq = res.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    println!("task {id} reaberta (revision={rev}, seq={seq})");
                }
            }
            TaskSubcommand::Status { id } => {
                let res = client
                    .call("task.get", serde_json::json!({ "task_id": id }))
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let st: TaskState = serde_json::from_value(res)?;
                    let assignee = st
                        .assignee
                        .as_ref()
                        .map_or("-".to_string(), ToString::to_string);
                    println!(
                        "task: {}\nstatus: {:?}\nrodada: {} (total: {})\nresponsável: {}\nrevisão: {}",
                        st.task_id, st.status, st.round, st.rounds_total, assignee, st.revision
                    );
                }
            }
            TaskSubcommand::Show { id } => {
                let state_val = client
                    .call("task.get", serde_json::json!({ "task_id": id }))
                    .await?;
                let events_val = client
                    .call(
                        "events.list",
                        serde_json::json!({
                            "filter": format!("tasks.{id}.>"),
                            "from_seq": Value::Null,
                            "limit": 200,
                        }),
                    )
                    .await?;
                if cli.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "state": state_val,
                            "events": events_val,
                        }))?
                    );
                } else {
                    let st: TaskState = serde_json::from_value(state_val)?;
                    let events: Vec<Event> = serde_json::from_value(events_val)?;
                    print!("{}", format_task_show(&st, &events));
                }
            }
        },
        Commands::Events(ev_cmd) => match ev_cmd.action {
            EventsSubcommand::List {
                filter,
                from,
                limit,
            } => {
                let res = client
                    .call(
                        "events.list",
                        serde_json::json!({
                            "filter": filter,
                            "from_seq": from,
                            "limit": limit,
                        }),
                    )
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let events: Vec<Event> = serde_json::from_value(res)?;
                    let use_color = io::stdout().is_terminal();
                    for ev in &events {
                        println!("{}", format_event_line(ev, use_color));
                    }
                }
            }
            EventsSubcommand::Tail { filter, from } => {
                let use_color = !cli.json && io::stdout().is_terminal();
                let mut stdout = io::stdout().lock();
                client
                    .subscribe_events(&filter, from, |ev| {
                        if cli.json {
                            let line = serde_json::to_string(&ev)?;
                            writeln!(stdout, "{line}")?;
                        } else {
                            writeln!(stdout, "{}", format_event_line(&ev, use_color))?;
                        }
                        stdout.flush()?;
                        Ok(())
                    })
                    .await?;
            }
        },
        Commands::Spawn {
            profile,
            role,
            workdir,
            task,
            managed_worktree,
            no_sandbox,
            extra_args,
        } => {
            let no_sandbox = cli.no_sandbox || no_sandbox;
            if no_sandbox && role != SessionRole::Lead {
                bail!("--no-sandbox só é permitido com --role lead");
            }
            if no_sandbox {
                eprintln!("aviso: abrindo o lead sem o sandbox do Octryx (--no-sandbox)");
            }
            let workdir = match workdir {
                Some(dir) => dir,
                None => std::env::current_dir().context("falha ao obter diretório atual")?,
            };
            let task_id = task.map(TaskId::new).transpose()?;
            let (cols, rows) = term::size();
            let params = SessionSpawnParams {
                profile,
                role,
                workdir,
                session_id: None,
                task_id,
                extra_args,
                env: current_env(),
                cols,
                rows,
                managed_worktree,
                no_sandbox,
            };
            let res = client
                .call(METHOD_SESSION_SPAWN, serde_json::to_value(&params)?)
                .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                let spawned: SessionSpawnResult = serde_json::from_value(res)?;
                println!("sessão {} criada (pid={})", spawned.session_id, spawned.pid);
                for warning in spawned.warnings {
                    eprintln!("aviso: {warning}");
                }
            }
        }
        Commands::Github { session_id, repo } => {
            let params = octryx_core::api::GithubEnableParams {
                session_id: SessionId::new(session_id)?,
                repo,
            };
            let res = client
                .call(
                    octryx_core::api::METHOD_GITHUB_ENABLE,
                    serde_json::to_value(params)?,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&res)?);
        }
        Commands::Sessions { all, action } => match action {
            Some(SessionsAction::Usage { id }) => {
                let usage: serde_json::Value =
                    serde_json::from_reader(io::stdin().lock().take(16384))?;
                let res = client
                    .call(
                        "session.usage",
                        serde_json::json!({"session_id":SessionId::new(id)?,"usage":usage}),
                    )
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            Some(SessionsAction::Metrics { id }) => {
                let params = SessionRef {
                    session_id: SessionId::new(id)?,
                };
                let res = client
                    .call("session.metrics", serde_json::to_value(params)?)
                    .await?;
                println!("{}", serde_json::to_string_pretty(&res)?);
            }
            Some(SessionsAction::Show { id }) => {
                let session_id = SessionId::new(id)?;
                let params = SessionRef { session_id };
                let res = client
                    .call(METHOD_SESSION_GET, serde_json::to_value(&params)?)
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let info: SessionInfo = serde_json::from_value(res)?;
                    print_session_details(&info);
                }
            }
            None => {
                let params = SessionListParams {
                    include_exited: all,
                };
                let res = client
                    .call(METHOD_SESSION_LIST, serde_json::to_value(&params)?)
                    .await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    let sessions: Vec<SessionInfo> = serde_json::from_value(res)?;
                    if sessions.is_empty() {
                        println!("nenhuma sessão");
                    } else {
                        for info in &sessions {
                            println!("{}", format_session_line(info));
                        }
                    }
                }
            }
        },
        Commands::Attach { id, run } => {
            let id = if run {
                let runs = list_runs(&mut client).await?;
                let info = runs
                    .iter()
                    .find(|r| r.run_id.as_str() == id)
                    .context("run não encontrada")?;
                attach_target(info)?
            } else {
                id
            };
            match crate::attach::run(client, id).await? {
                crate::attach::AttachOutcome::Detached => {}
                crate::attach::AttachOutcome::Exited(Some(code)) if code != 0 => {
                    std::process::exit(code);
                }
                crate::attach::AttachOutcome::Exited(_) => {}
            }
        }
        Commands::Kill { id, grace_ms } => {
            let session_id = SessionId::new(id)?;
            let params = SessionKillParams {
                session_id: session_id.clone(),
                grace_ms,
            };
            let res = client
                .call(METHOD_SESSION_KILL, serde_json::to_value(&params)?)
                .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!("sessão {session_id} encerrada");
            }
        }
        Commands::Stop { all } => {
            if !all {
                bail!("octryx stop exige --all (kill switch de todas as sessões)");
            }
            let mut res = client.call(METHOD_SYSTEM_STOP_ALL, Value::Null).await?;
            // Só depois do `stop_all` aceito: numa sessão de agente ele é recusado e nada muda.
            let ping: SystemPingResult =
                serde_json::from_value(client.call("system.ping", Value::Null).await?)?;
            drop(client);
            stop::terminate_daemon(&data_dir, ping.pid).await?;
            if cli.json {
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("daemon_stopped".to_string(), Value::Bool(true));
                }
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                let count = res
                    .get("stopped_sessions")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                println!("{count} sessão(ões) encerrada(s); daemon parado");
            }
        }
        Commands::Runs {
            action: Some(RunsAction::Inspect { run }),
            ..
        } => return runtime::inspect(&mut client, RunId::new(run)?, cli.json).await,
        Commands::Runs { all, action: None } => {
            let runs = list_runs(&mut client).await?;
            let shown: Vec<&RunInfo> = if all {
                runs.iter().collect()
            } else {
                runs.iter()
                    .filter(|run| run.status != RunStatus::Ended)
                    .collect()
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&shown)?);
            } else if shown.is_empty() {
                println!("nenhuma run");
            } else {
                for info in shown {
                    println!("{}", format_run_line(info));
                }
            }
        }
        Commands::Pause { run } => {
            let cwd = std::env::current_dir().context("falha ao obter diretório atual")?;
            let run_id = match run {
                Some(id) => RunId::new(id)?,
                None => {
                    let runs = list_runs(&mut client).await?;
                    crate::launcher::pick_single_status(&runs, &cwd, RunStatus::Active)?
                }
            };
            let params = RunPauseParams {
                run_id: Some(run_id.clone()),
                token: None,
                reason: PauseReason::UserPause,
            };
            let payload = serde_json::to_value(&params)?;
            let res = if cli.json {
                client.call(METHOD_RUN_PAUSE, payload).await?
            } else {
                runtime::transition(&data_dir, &mut client, &run_id, METHOD_RUN_PAUSE, payload)
                    .await?
            };
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!("run {run_id} pausada");
            }
        }
        Commands::End { run } => {
            let run_id = RunId::new(run)?;
            let params = RunRef {
                run_id: run_id.clone(),
            };
            let res = client
                .call(METHOD_RUN_END, serde_json::to_value(&params)?)
                .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!("run {run_id} encerrada");
            }
        }
        Commands::Approvals => {
            let res = client
                .call(METHOD_APPROVAL_LIST, serde_json::json!({}))
                .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                let listed: ApprovalListResult = serde_json::from_value(res)?;
                if listed.pending.is_empty() {
                    println!("nenhum pedido pendente");
                } else {
                    for req in &listed.pending {
                        println!("{}", format_approval_line(req));
                    }
                }
            }
        }
        Commands::Approve { id, note } => {
            decide_approval(&mut client, cli.json, id, true, note).await?;
        }
        Commands::Deny { id, note } => {
            decide_approval(&mut client, cli.json, id, false, note).await?;
        }
    }

    Ok(())
}

fn run_init(force: bool, json: bool) -> Result<()> {
    let cwd = std::env::current_dir().context("falha ao obter diretório atual")?;
    let target = cwd.join("octryx.toml");
    let contents = OctryxConfig::default_template_toml();
    let existed = target.exists();

    if force {
        fs::write(&target, &contents)
            .with_context(|| format!("falha ao gravar '{}'", target.display()))?;
    } else {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                file.write_all(contents.as_bytes())
                    .with_context(|| format!("falha ao gravar '{}'", target.display()))?;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                bail!(
                    "'{}' já existe; use `--force` para sobrescrever",
                    target.display()
                );
            }
            Err(err) => {
                return Err(err).with_context(|| format!("falha ao criar '{}'", target.display()));
            }
        }
    }

    let playbook_target = cwd.join(octryx_core::config::PLAYBOOK_FILE);
    let playbook_created = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&playbook_target)
    {
        Ok(mut file) => {
            file.write_all(octryx_core::config::default_playbook_template().as_bytes())
                .with_context(|| format!("falha ao gravar '{}'", playbook_target.display()))?;
            true
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => false,
        Err(err) => {
            return Err(err)
                .with_context(|| format!("falha ao criar '{}'", playbook_target.display()));
        }
    };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "path": target.display().to_string(),
                "overwritten": existed && force,
                "playbook_path": playbook_target.display().to_string(),
                "playbook_created": playbook_created,
            }))?
        );
    } else {
        println!("octryx.toml criado em {}", target.display());
        if playbook_created {
            println!(
                "{} criado em {}",
                octryx_core::config::PLAYBOOK_FILE,
                playbook_target.display()
            );
        } else {
            println!(
                "{} já existe; mantido sem alterações",
                octryx_core::config::PLAYBOOK_FILE
            );
        }
    }
    Ok(())
}

fn parse_role(raw: &str) -> Result<SessionRole, String> {
    match raw {
        "worker" => Ok(SessionRole::Worker),
        "lead" => Ok(SessionRole::Lead),
        "reviewer" => Ok(SessionRole::Reviewer),
        other => Err(format!(
            "papel inválido '{other}' (use worker, lead ou reviewer)"
        )),
    }
}

fn current_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// `git rev-parse HEAD` no diretório (worktree da sessão / cwd do hook).
pub(crate) fn git_rev_parse_head(dir: &Path) -> Result<String, String> {
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .map_err(|err| format!("git rev-parse HEAD: {err}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!(
                "git rev-parse HEAD falhou (código {})",
                out.status.code().unwrap_or(-1)
            )
        } else {
            format!("git rev-parse HEAD falhou: {err}")
        });
    }
    let hash = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if hash.is_empty() {
        return Err("git rev-parse HEAD devolveu vazio".into());
    }
    Ok(hash)
}

fn task_status_name(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Created => "CREATED",
        TaskStatus::Assigned => "ASSIGNED",
        TaskStatus::InProgress => "IN_PROGRESS",
        TaskStatus::Submitted => "SUBMITTED",
        TaskStatus::Checking => "CHECKING",
        TaskStatus::Reviewing => "REVIEWING",
        TaskStatus::ChangesRequested => "CHANGES_REQUESTED",
        TaskStatus::Approved => "APPROVED",
        TaskStatus::Blocked => "BLOCKED",
        TaskStatus::Escalated => "ESCALATED",
        TaskStatus::Cancelled => "CANCELLED",
    }
}

fn last_event_of<'a>(events: &'a [Event], types: &[&str]) -> Option<&'a Event> {
    events
        .iter()
        .rev()
        .find(|ev| types.iter().any(|t| ev.event_type == *t))
}

fn format_task_show(state: &TaskState, events: &[Event]) -> String {
    let assignee = state
        .assignee
        .as_ref()
        .map_or_else(|| "-".to_string(), ToString::to_string);
    let mut out = format!(
        "task: {}\nstatus: {}\nrodada: {} (total: {})\nresponsável: {}\nrevisão: {}\n",
        state.task_id,
        task_status_name(state.status),
        state.round,
        state.rounds_total,
        assignee,
        state.revision
    );

    if let Some(ev) = last_event_of(events, &["checks.passed", "checks.failed"]) {
        out.push_str(&format!("\núltimo check ({}):\n", ev.event_type));
        match serde_json::from_value::<TaskChecksPayload>(ev.payload.clone()) {
            Ok(payload) => {
                out.push_str(&format!("  rodada: {}\n", payload.round));
                out.push_str(&format!("  commit: {}\n", payload.commit));
                if payload.scope_violations.is_empty() {
                    out.push_str("  escopo: ok\n");
                } else {
                    out.push_str(&format!(
                        "  escopo: {}\n",
                        payload.scope_violations.join(", ")
                    ));
                }
                if payload.sensitive_findings.is_empty() {
                    out.push_str("  sensível: nenhum\n");
                } else {
                    out.push_str(&format!(
                        "  sensível: {}\n",
                        payload.sensitive_findings.join("; ")
                    ));
                }
                for result in &payload.results {
                    let mark = if result.ok { "ok" } else { "falhou" };
                    let exit = result
                        .exit_code
                        .map_or_else(|| "-".to_string(), |c| c.to_string());
                    let timeout = if result.timed_out { " timeout" } else { "" };
                    out.push_str(&format!(
                        "  [{mark}] {}  exit={exit}  {}ms{timeout}\n",
                        result.command, result.duration_ms
                    ));
                    if !result.output_tail.trim().is_empty() {
                        for line in result.output_tail.lines() {
                            out.push_str(&format!("    {line}\n"));
                        }
                    }
                }
            }
            Err(_) => {
                out.push_str(&format!("  payload: {}\n", ev.payload));
            }
        }
    }

    if let Some(ev) = last_event_of(events, &["approved", "changes_requested"]) {
        out.push_str(&format!("\núltimo veredito ({}):\n", ev.event_type));
        match serde_json::from_value::<TaskVerdictPayload>(ev.payload.clone()) {
            Ok(payload) => {
                out.push_str(&format!("  rodada: {}\n", payload.round));
                out.push_str(&format!("  revisor: {}\n", payload.reviewer_profile));
                out.push_str(&format!("  tentativas: {}\n", payload.attempts));
                out.push_str(&format!("  resumo: {}\n", payload.verdict.summary));
                for item in &payload.verdict.items {
                    let file = item.file.as_deref().unwrap_or("-");
                    let suggestion = item
                        .suggestion
                        .as_deref()
                        .map(|s| format!(" → {s}"))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "  - {file}: {} ({:?}, critério {}){suggestion}\n",
                        item.issue, item.severity, item.acceptance_ref
                    ));
                }
            }
            Err(_) => {
                out.push_str(&format!("  payload: {}\n", ev.payload));
            }
        }
    }

    out
}

async fn run_signal(
    data_dir: Option<PathBuf>,
    json: bool,
    kind: SignalKind,
    commit: Option<String>,
    note: Option<String>,
) -> Result<()> {
    match run_signal_inner(data_dir, json, kind, commit, note).await {
        Ok(()) => Ok(()),
        Err(err) => {
            eprintln!("{err:#}");
            Ok(())
        }
    }
}

async fn run_signal_inner(
    data_dir: Option<PathBuf>,
    json: bool,
    kind: SignalKind,
    commit: Option<String>,
    note: Option<String>,
) -> Result<()> {
    let token = std::env::var(SESSION_TOKEN_ENV).unwrap_or_default();
    let signal = match kind {
        SignalKind::Submitted => {
            let commit = match commit {
                Some(hash) if !hash.trim().is_empty() => hash.trim().to_string(),
                _ => {
                    let cwd = std::env::current_dir().context("falha ao obter diretório atual")?;
                    git_rev_parse_head(&cwd).map_err(|err| anyhow::anyhow!(err))?
                }
            };
            TaskSignal::Submitted {
                commit,
                summary: note.filter(|s| !s.trim().is_empty()),
            }
        }
        SignalKind::Progress => {
            let note = note
                .filter(|s| !s.trim().is_empty())
                .context("octryx signal progress exige --note")?;
            TaskSignal::Progress { note }
        }
        SignalKind::Blocked => {
            let reason = note
                .filter(|s| !s.trim().is_empty())
                .context("octryx signal blocked exige --note")?;
            TaskSignal::Blocked { reason }
        }
    };
    let params = TaskSignalParams { token, signal };
    let data_dir = resolve_data_dir(data_dir)?;
    let result = tokio::time::timeout(HOOK_DEADLINE, async {
        let mut client = ControlClient::connect(&data_dir).await?;
        client
            .call(METHOD_TASK_SIGNAL, serde_json::to_value(&params)?)
            .await
    })
    .await
    .context("octryx signal: o daemon não respondeu a tempo")??;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let reported: TaskSignalResult = serde_json::from_value(result)?;
    if reported.already_received {
        println!(
            "task {} já recebido, em avaliação (rodada {})",
            reported.task_id, reported.round
        );
        return Ok(());
    }
    println!(
        "task {} sinalizada → {} (rodada {})",
        reported.task_id,
        task_status_name(reported.status),
        reported.round
    );
    Ok(())
}

fn role_name(role: SessionRole) -> &'static str {
    match role {
        SessionRole::Lead => "lead",
        SessionRole::Worker => "worker",
        SessionRole::Reviewer => "reviewer",
    }
}

fn format_run_line(info: &RunInfo) -> String {
    format!(
        "{}  {}  lead={}  {}",
        info.run_id,
        run_status_label(info.status),
        info.lead_session_id,
        info.workdir.display()
    )
}

fn attach_target(info: &RunInfo) -> Result<String> {
    let id = &info.run_id;
    match info.status {
        RunStatus::Active if info.sessions.contains(&info.lead_session_id) => {
            Ok(info.lead_session_id.to_string())
        }
        RunStatus::Paused => {
            anyhow::bail!("run {id} em PAUSED. Escolha o lead e use --resume {id}")
        }
        RunStatus::Ended | RunStatus::Ending => {
            anyhow::bail!("run {id} encerrada ou em encerramento")
        }
        state => anyhow::bail!(
            "run {id} em {} sem lead disponível. Confira octryx runs antes de repetir octryx attach --run {id}",
            run_status_label(state)
        ),
    }
}

fn run_status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Active => "ACTIVE",
        RunStatus::Pausing => "PAUSING",
        RunStatus::Paused => "PAUSED",
        RunStatus::Resuming => "RESUMING",
        RunStatus::Ending => "ENDING",
        RunStatus::Ended => "ENDED",
    }
}

fn format_session_line(info: &SessionInfo) -> String {
    let pid = info
        .pid
        .map_or_else(|| "-".to_string(), |pid| pid.to_string());
    let warning = info
        .warning
        .as_deref()
        .map_or_else(String::new, |warning| format!("  warning={warning}"));
    let sandbox = crate::launcher::sandbox_kind_label(info.sandbox.kind);
    let sandbox = match info.sandbox.reason.as_deref() {
        Some(mode) if mode.starts_with("strict (") || mode.starts_with("standard (proxy") => {
            format!("{sandbox} {mode}")
        }
        _ => sandbox.to_owned(),
    };
    format!(
        "{}  {}  {}  {}  sandbox={sandbox}  pid={pid}  attached={}{}",
        info.session_id,
        info.profile,
        role_name(info.role),
        info.state,
        info.attached_clients,
        warning
    )
}

fn print_session_details(info: &SessionInfo) {
    if let Some(name) = &info.function {
        println!("função: {name}");
        println!("permissões: {}", info.permissions.join(", "));
    }
    let pid = info
        .pid
        .map_or_else(|| "-".to_string(), |pid| pid.to_string());
    let task = info
        .task_id
        .as_ref()
        .map_or_else(|| "-".to_string(), ToString::to_string);
    let native = info.native_session_id.as_deref().unwrap_or("-");
    let ended = info
        .ended_at
        .map_or_else(|| "-".to_string(), |ts| ts.to_rfc3339());
    let reason = info.end_reason.as_deref().unwrap_or("-");
    let warning = info.warning.as_deref().unwrap_or("-");
    let sandbox_kind = crate::launcher::sandbox_kind_label(info.sandbox.kind);
    let sandbox_reason = info.sandbox.reason.as_deref().unwrap_or("-");
    println!(
        "id: {}\nprofile: {}\nadapter: {}\nrole: {}\nstate: {}\nsandbox: {sandbox_kind}\nsandbox_reason: {sandbox_reason}\npid: {pid}\nworkdir: {}\ntask: {task}\nnative: {native}\nstarted: {}\nended: {ended}\nend_reason: {reason}\nwarning: {warning}\nattached: {}",
        info.session_id,
        info.profile,
        info.adapter,
        role_name(info.role),
        info.state,
        info.workdir.display(),
        info.started_at.to_rfc3339(),
        info.attached_clients
    );
}

async fn run_mcp(data_dir: Option<PathBuf>) -> Result<()> {
    crate::mcp::run(data_dir).await
}

fn is_pre_exec_event(event: &str) -> bool {
    matches!(event, "PreToolUse" | "PreInvocation" | "preToolUse")
}

fn hook_call_deadline(event: &str, deadline_secs: Option<u64>) -> Duration {
    if is_pre_exec_event(event) {
        Duration::from_secs(deadline_secs.unwrap_or_else(|| {
            octryx_adapters::cli_hook_deadline_secs(octryx_adapters::DEFAULT_APPROVAL_TIMEOUT_SECS)
        }))
    } else {
        HOOK_DEADLINE
    }
}

async fn decide_approval(
    client: &mut ControlClient,
    json: bool,
    id: String,
    approve: bool,
    note: Option<String>,
) -> Result<()> {
    let params = ApprovalDecideParams {
        expected_late: None,
        approval_id: id.clone(),
        approve,
        note,
    };
    let res = client
        .call(METHOD_APPROVAL_DECIDE, serde_json::to_value(&params)?)
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else if approve {
        println!("pedido {id} aprovado");
    } else {
        println!("pedido {id} negado");
    }
    Ok(())
}

fn format_approval_line(req: &ApprovalRequest) -> String {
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
    let status = if req.waiting_decision {
        "  status=agente esperando decisão"
    } else {
        ""
    };
    let command = if req.command.is_empty() {
        req.summary.as_str()
    } else {
        req.command.as_str()
    };
    let mut out = format!(
        "{}  sess={}  {}  tool={}  task={task}  regra={rule}  pasta={workdir}  pedido={}  expira={}{status}\n  comando: {command}",
        req.approval_id,
        req.session_id,
        role_name(req.role),
        req.tool,
        req.requested_at.to_rfc3339(),
        req.expires_at.to_rfc3339(),
    );
    if !req.targets.is_empty() {
        out.push_str(&format!("\n  alvos: {}", req.targets.join(", ")));
    }
    if req.command_truncated {
        out.push_str("\n  AVISO: comando cortado acima de 16 KiB; só pode ser negado");
    }
    out
}

fn emit_hook_output(output: &HookOutput) {
    if !output.stdout.is_empty() {
        print!("{}", output.stdout);
        let _ = io::stdout().flush();
    }
    if !output.stderr.is_empty() {
        eprint!("{}", output.stderr);
        if !output.stderr.ends_with('\n') {
            eprintln!();
        }
        let _ = io::stderr().flush();
    }
}

fn hook_output_for(harness: &str, event: &str, reported: &HookReportResult) -> HookOutput {
    adapter_for_harness(harness)
        .map(|adapter| adapter.hook_output(event, reported.decision.as_ref()))
        .unwrap_or_default()
}

async fn run_hook(
    data_dir: Option<PathBuf>,
    json: bool,
    harness: String,
    event: String,
    rest: Vec<String>,
    deadline_secs: Option<u64>,
) -> Result<()> {
    if event == CLAUDE_READ_GUARD_EVENT {
        // Local e fechado: qualquer erro nega. Exit 2 bloqueia a tool no Claude Code.
        if let Err(reason) = run_read_guard(&harness, &event, &rest) {
            eprintln!("{reason}");
            std::process::exit(2);
        }
        return Ok(());
    }
    match run_hook_inner(
        data_dir,
        json,
        harness.clone(),
        event.clone(),
        rest,
        deadline_secs,
    )
    .await
    {
        Ok(output) => {
            emit_hook_output(&output);
            if output.exit_code != 0 {
                std::process::exit(output.exit_code);
            }
            Ok(())
        }
        Err(err) => {
            if matches!(event.as_str(), "PreToolUse" | "preToolUse") {
                let reason = format!(
                    "octryx hook: {err:#}. Comando negado por segurança; peça ao humano para rodar `octryx doctor`."
                );
                if let Some(adapter) = adapter_for_harness(&harness) {
                    let decision = octryx_core::api::HookDecision {
                        action: octryx_core::api::HookAction::Deny,
                        reason,
                        rule: None,
                    };
                    let output = adapter.hook_output("PreToolUse", Some(&decision));
                    emit_hook_output(&output);
                    if output.exit_code != 0 {
                        std::process::exit(output.exit_code);
                    }
                } else {
                    eprintln!("{reason}");
                    std::process::exit(2);
                }
            } else {
                eprintln!("{err:#}");
            }
            Ok(())
        }
    }
}

fn run_read_guard(harness: &str, event: &str, rest: &[String]) -> Result<(), String> {
    let payload = hook_payload(harness, event, &[]).map_err(|err| format!("{err:#}"))?;
    let home = std::env::var_os("HOME").ok_or("octryx hook: HOME ausente")?;
    claude_read_guard(&payload, Path::new(&home), rest.first().map(String::as_str))
}

async fn run_hook_inner(
    data_dir: Option<PathBuf>,
    json: bool,
    harness: String,
    event: String,
    rest: Vec<String>,
    deadline_secs: Option<u64>,
) -> Result<HookOutput> {
    let payload = hook_payload(&harness, &event, &rest)?;
    let token = std::env::var(SESSION_TOKEN_ENV).unwrap_or_default();
    if matches!(event.as_str(), "PreToolUse" | "preToolUse") && token.trim().is_empty() {
        anyhow::bail!("sessão sem token; inicie uma sessão pelo Octryx");
    }
    let params = HookReportParams {
        token,
        harness,
        event,
        payload,
    };
    let data_dir = resolve_data_dir(data_dir)?;
    let deadline = hook_call_deadline(&params.event, deadline_secs);
    let result = tokio::time::timeout(deadline, async {
        let mut client = ControlClient::connect(&data_dir)
            .await
            .context("daemon indisponível; inicie o daemon")?;
        client
            .call(METHOD_HOOK_REPORT, serde_json::to_value(&params)?)
            .await
    })
    .await
    .context("octryx hook: o daemon não respondeu a tempo")??;
    if is_pre_exec_event(&params.event) {
        let reported: HookReportResult = serde_json::from_value(result)?;
        return Ok(hook_output_for(&params.harness, &params.event, &reported));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(HookOutput::default());
    }
    let reported: HookReportResult = serde_json::from_value(result)?;
    match reported.state_change {
        Some(change) => println!(
            "hook {} na sessão {} → {}",
            params.event, reported.session_id, change.state
        ),
        None => println!(
            "hook {} na sessão {} (sem mudança de estado)",
            params.event, reported.session_id
        ),
    }
    Ok(HookOutput::default())
}

fn hook_payload(harness: &str, event: &str, rest: &[String]) -> Result<Value> {
    if harness == "codex" && event == "notify" {
        let raw = rest
            .last()
            .context("octryx hook codex notify exige o JSON no último argumento")?;
        serde_json::from_str(raw).with_context(|| "JSON inválido no argumento do notify")
    } else {
        let mut raw = String::new();
        io::stdin()
            .read_to_string(&mut raw)
            .context("falha ao ler JSON do stdin")?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            Ok(Value::Object(serde_json::Map::new()))
        } else {
            serde_json::from_str(trimmed).context("JSON inválido no stdin")
        }
    }
}

fn format_event_line(ev: &Event, color: bool) -> String {
    let type_tag = if color {
        let code = match ev.event_type.as_str() {
            "created" | "assigned" | "started" => "36",    // cyan
            "approved" | "checks.passed" => "32",          // green
            "changes_requested" | "checks.failed" => "33", // yellow
            "escalated" | "blocked" | "cancelled" => "31", // red
            _ => "35",                                     // magenta
        };
        format!("\x1b[{code}m{}\x1b[0m", ev.event_type)
    } else {
        ev.event_type.clone()
    };

    let task = ev
        .task_id
        .as_ref()
        .map_or_else(|| "-".to_string(), ToString::to_string);
    format!(
        "{} [{}] {} ({}) src={} task={} payload={}",
        ev.ts.to_rfc3339(),
        ev.id,
        ev.subject,
        type_tag,
        ev.source,
        task,
        ev.payload
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn attach_by_run_requires_current_live_lead() {
        let mut info:RunInfo=serde_json::from_value(serde_json::json!({"run_id":"run-test","status":"ACTIVE","sessions":["worker","lead"],"lead_session_id":"lead","workdir":"."})).unwrap();
        assert_eq!(attach_target(&info).unwrap(), "lead");
        info.sessions.pop();
        assert!(attach_target(&info).is_err());
        info.status = RunStatus::Paused;
        assert!(
            attach_target(&info)
                .unwrap_err()
                .to_string()
                .contains("--resume run-test")
        );
        info.status = RunStatus::Resuming;
        assert!(
            attach_target(&info)
                .unwrap_err()
                .to_string()
                .contains("RESUMING")
        );
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn profile_args_go_to_the_launcher() {
        let cli = Cli::try_parse_from(["octryx", "claude", "--version"]).unwrap();
        assert!(!cli.no_sandbox);
        match cli.command {
            Commands::Launch(args) => assert_eq!(args, ["claude", "--version"]),
            other => panic!("esperado Launch, obtido {other:?}"),
        }
    }

    #[test]
    fn no_sandbox_parses_in_both_positions_and_respects_double_dash() {
        // Antes do perfil
        let cli =
            Cli::try_parse_from(["octryx", "--no-sandbox", "claude", "--model", "opus"]).unwrap();
        assert!(cli.no_sandbox);
        match cli.command {
            Commands::Launch(args) => assert_eq!(args, ["claude", "--model", "opus"]),
            other => panic!("esperado Launch, obtido {other:?}"),
        }

        // Depois do perfil (consumida pelo launcher)
        let cli =
            Cli::try_parse_from(["octryx", "claude", "--no-sandbox", "--model", "opus"]).unwrap();
        assert!(!cli.no_sandbox);
        match cli.command {
            Commands::Launch(args) => {
                let (_, _, no_sb, rest) = crate::launcher::take_launcher_flags(args[1..].to_vec());
                assert!(no_sb);
                assert_eq!(rest, ["--model", "opus"]);
            }
            other => panic!("esperado Launch, obtido {other:?}"),
        }

        // Depois de `--` no launcher (não interpretada)
        let cli = Cli::try_parse_from(["octryx", "claude", "--", "--no-sandbox"]).unwrap();
        assert!(!cli.no_sandbox);
        match cli.command {
            Commands::Launch(args) => {
                let (_, _, no_sb, rest) = crate::launcher::take_launcher_flags(args[1..].to_vec());
                assert!(!no_sb);
                assert_eq!(rest, ["--", "--no-sandbox"]);
            }
            other => panic!("esperado Launch, obtido {other:?}"),
        }

        // Antes do perfil e repetida depois de `--`
        let cli = Cli::try_parse_from(["octryx", "--no-sandbox", "claude", "--", "--no-sandbox"])
            .unwrap();
        assert!(cli.no_sandbox);
        match cli.command {
            Commands::Launch(args) => {
                let (_, _, no_sb, rest) = crate::launcher::take_launcher_flags(args[1..].to_vec());
                assert!(!no_sb);
                assert_eq!(rest, ["--", "--no-sandbox"]);
            }
            other => panic!("esperado Launch, obtido {other:?}"),
        }

        // Em `spawn --role lead`
        let cli = Cli::try_parse_from([
            "octryx",
            "spawn",
            "claude",
            "--role",
            "lead",
            "--no-sandbox",
        ])
        .unwrap();
        match cli.command {
            Commands::Spawn {
                role,
                no_sandbox,
                extra_args,
                ..
            } => {
                assert_eq!(role, SessionRole::Lead);
                assert!(no_sandbox);
                assert!(extra_args.is_empty());
            }
            other => panic!("esperado Spawn, obtido {other:?}"),
        }

        // Em `spawn --role lead -- --no-sandbox`
        let cli = Cli::try_parse_from([
            "octryx",
            "spawn",
            "claude",
            "--role",
            "lead",
            "--",
            "--no-sandbox",
        ])
        .unwrap();
        match cli.command {
            Commands::Spawn {
                role,
                no_sandbox,
                extra_args,
                ..
            } => {
                assert_eq!(role, SessionRole::Lead);
                assert!(!no_sandbox);
                assert_eq!(extra_args, ["--no-sandbox"]);
            }
            other => panic!("esperado Spawn, obtido {other:?}"),
        }

        // `octryx --no-sandbox spawn claude --role lead`
        let cli = Cli::try_parse_from([
            "octryx",
            "--no-sandbox",
            "spawn",
            "claude",
            "--role",
            "lead",
        ])
        .unwrap();
        assert!(cli.no_sandbox);
        match cli.command {
            Commands::Spawn { role, .. } => assert_eq!(role, SessionRole::Lead),
            other => panic!("esperado Spawn, obtido {other:?}"),
        }
    }

    #[test]
    fn mcp_is_a_subcommand() {
        let cli = Cli::try_parse_from(["octryx", "mcp"]).unwrap();
        match cli.command {
            Commands::Mcp { rest } => assert!(rest.is_empty()),
            other => panic!("esperado Mcp, obtido {other:?}"),
        }
    }

    #[test]
    fn signal_stop_and_task_show_are_subcommands() {
        let cli = Cli::try_parse_from([
            "octryx",
            "signal",
            "submitted",
            "--commit",
            "abc123",
            "--note",
            "pronto",
        ])
        .unwrap();
        match cli.command {
            Commands::Signal { kind, commit, note } => {
                assert_eq!(kind, SignalKind::Submitted);
                assert_eq!(commit.as_deref(), Some("abc123"));
                assert_eq!(note.as_deref(), Some("pronto"));
            }
            other => panic!("esperado Signal, obtido {other:?}"),
        }

        let cli = Cli::try_parse_from(["octryx", "stop", "--all"]).unwrap();
        match cli.command {
            Commands::Stop { all } => assert!(all),
            other => panic!("esperado Stop, obtido {other:?}"),
        }

        let cli = Cli::try_parse_from(["octryx", "task", "show", "TASK-B2"]).unwrap();
        match cli.command {
            Commands::Task(TaskCmd {
                action: TaskSubcommand::Show { id },
            }) => assert_eq!(id, "TASK-B2"),
            other => panic!("esperado task show, obtido {other:?}"),
        }
    }

    #[test]
    fn approvals_approve_and_deny_are_subcommands() {
        let cli = Cli::try_parse_from(["octryx", "approvals"]).unwrap();
        match cli.command {
            Commands::Approvals => {}
            other => panic!("esperado Approvals, obtido {other:?}"),
        }

        let cli = Cli::try_parse_from(["octryx", "approve", "appr-1", "--note", "ok"]).unwrap();
        match cli.command {
            Commands::Approve { id, note } => {
                assert_eq!(id, "appr-1");
                assert_eq!(note.as_deref(), Some("ok"));
            }
            other => panic!("esperado Approve, obtido {other:?}"),
        }

        let cli = Cli::try_parse_from(["octryx", "deny", "appr-2"]).unwrap();
        match cli.command {
            Commands::Deny { id, note } => {
                assert_eq!(id, "appr-2");
                assert!(note.is_none());
            }
            other => panic!("esperado Deny, obtido {other:?}"),
        }
    }

    #[test]
    fn format_approval_line_shows_full_command_workdir_waiting_and_truncation() {
        let req: ApprovalRequest = serde_json::from_value(serde_json::json!({
            "approval_id": "apr-1",
            "session_id": "sess-w1",
            "role": "worker",
            "task_id": "TASK-1",
            "tool": "Bash",
            "summary": "echo short",
            "command": "echo line1\\n\\x1b[31m<redacted>",
            "command_truncated": true,
            "workdir": "/repo/sub",
            "rule": "ask-echo",
            "targets": ["/repo/sub/a", "/other/b"],
            "requested_at": "2026-12-22T12:00:00Z",
            "expires_at": "2026-12-22T12:02:00Z",
            "waiting_decision": true
        }))
        .unwrap();
        let line = format_approval_line(&req);
        assert!(line.contains("apr-1"), "{line}");
        assert!(line.contains("pasta=/repo/sub"), "{line}");
        assert!(line.contains("regra=ask-echo"), "{line}");
        assert!(line.contains("alvos: /repo/sub/a, /other/b"), "{line}");
        assert!(line.contains("status=agente esperando decisão"), "{line}");
        assert!(line.contains("echo line1\\n\\x1b[31m<redacted>"), "{line}");
        assert!(line.contains("só pode ser negado"), "{line}");
    }

    #[test]
    fn task_show_formats_checks_and_verdict() {
        use chrono::{TimeZone, Utc};
        use octryx_core::{EventBuilder, EventId, Participant, Subject, TaskId};
        use serde_json::json;

        let ts = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();
        let task_id = TaskId::new("TASK-B2").unwrap();
        let state = TaskState {
            task_id: task_id.clone(),
            run_id: None,
            status: TaskStatus::ChangesRequested,
            round: 1,
            rounds_total: 2,
            assignee: Some(Participant::agent("worker-1").unwrap()),
            revision: 4,
            created_at: ts,
            updated_at: ts,
            last_diff_hash: None,
            last_failure_sig: None,
            contract: None,
            base_commit: None,
        };
        let checks = EventBuilder::new(
            Subject::parse("tasks.TASK-B2.checks.failed").unwrap(),
            "checks.failed",
        )
        .task_id(task_id.clone())
        .round(1)
        .payload(json!({
            "round": 1,
            "commit": "abc123def",
            "results": [{
                "command": "cargo test",
                "ok": false,
                "exit_code": 1,
                "duration_ms": 120,
                "output_tail": "1 failed",
                "timed_out": false
            }],
            "scope_violations": ["secret.txt"],
            "sensitive_findings": ["src/lib.rs:3 [email]"],
            "diff_hash": "deadbeef",
            "failure_signature": "cargo-test-1"
        }))
        .build_with_source(Participant::Core, EventId::new(), ts);
        let verdict = EventBuilder::new(
            Subject::parse("tasks.TASK-B2.changes_requested").unwrap(),
            "changes_requested",
        )
        .task_id(task_id)
        .round(1)
        .payload(json!({
            "round": 1,
            "verdict": {
                "verdict": "changes_requested",
                "summary": "Falta teste do parser",
                "items": [{
                    "file": "src/lib.rs",
                    "issue": "parser nao cobre NDJSON",
                    "severity": "high",
                    "acceptance_ref": 1,
                    "suggestion": "adicione fixture"
                }]
            },
            "reviewer_profile": "claude",
            "attempts": 1
        }))
        .build_with_source(Participant::Core, EventId::new(), ts);

        let shown = format_task_show(&state, &[checks, verdict]);
        assert!(shown.contains("task: TASK-B2"), "{shown}");
        assert!(shown.contains("status: CHANGES_REQUESTED"), "{shown}");
        assert!(shown.contains("rodada: 1 (total: 2)"), "{shown}");
        assert!(shown.contains("último check (checks.failed)"), "{shown}");
        assert!(shown.contains("commit: abc123def"), "{shown}");
        assert!(shown.contains("escopo: secret.txt"), "{shown}");
        assert!(shown.contains("sensível: src/lib.rs:3 [email]"), "{shown}");
        assert!(shown.contains("[falhou] cargo test"), "{shown}");
        assert!(shown.contains("1 failed"), "{shown}");
        assert!(
            shown.contains("último veredito (changes_requested)"),
            "{shown}"
        );
        assert!(shown.contains("revisor: claude"), "{shown}");
        assert!(shown.contains("Falta teste do parser"), "{shown}");
        assert!(
            shown.contains("src/lib.rs: parser nao cobre NDJSON"),
            "{shown}"
        );
    }
}

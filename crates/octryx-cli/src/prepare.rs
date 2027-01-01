//! Diagnóstico local e determinístico. Nunca executar comandos sugeridos pelo projeto.
use anyhow::{Context, Result, ensure};
#[cfg(test)]
use octryx_client::readiness::project;
use octryx_client::readiness::{Check, check, implementation};
use octryx_core::{LeadSandboxMode, OctryxConfig, WorkerSandboxMode, config::ConfigSources};
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Debug, clap::Args)]
pub struct Args {
    /// Perfil de execução a verificar.
    #[arg(long, default_value = "claude")]
    perfil: String,
    /// Também exigir uma referência vigente no cofre do operador.
    #[arg(long)]
    cofre: bool,
    /// Limitar a revalidação a uma dimensão.
    #[arg(long, value_enum)]
    somente: Option<Area>,
    /// Propor o comando de validação para um projeto legado.
    #[arg(long)]
    validacao: Option<String>,
    /// Criar octryx-playbook.md somente se ainda não existir.
    #[arg(long, requires = "validacao")]
    aplicar: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum, PartialEq)]
enum Area {
    Projeto,
    Equipe,
}
pub(super) fn root() -> Result<PathBuf> {
    let cwd = std::env::current_dir()?.canonicalize()?;
    cwd.ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_owned)
        .context("abra uma worktree Git")
}
pub(super) fn config(root: &Path) -> Result<(OctryxConfig, ConfigSources)> {
    OctryxConfig::load_with_sources(root, &std::env::home_dir().context("HOME ausente")?)
        .map_err(|_| anyhow::anyhow!("confira o TOML global e o do projeto com octryx config show"))
}
fn executable(command: &str) -> bool {
    let valid = |p: &Path| {
        p.is_absolute()
            && p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if command.contains('/') {
        return valid(Path::new(command));
    }
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|p| valid(&p.join(command)))
}
fn team(dir: &Path, args: &Args) -> Result<Vec<Check>> {
    let (cfg, sources) = config(dir)?;
    let Some(profile) = cfg.agents.get(&args.perfil) else {
        return Ok(vec![check(
            "perfil",
            false,
            "ausente",
            "Use octryx setup ou --perfil com um perfil configurado.",
        )]);
    };
    let source = |key: &str| sources.get(key).map(String::as_str).unwrap_or("default");
    let os = cfg.policy.lead_sandbox == LeadSandboxMode::Os
        && cfg.policy.worker_sandbox != WorkerSandboxMode::None;
    let mut result = vec![
        check(
            "cliente instalado",
            executable(&profile.command),
            format!(
                "{} · origem {}",
                profile.adapter,
                source(&format!("agents.{}.command", args.perfil))
            ),
            "Instale o cliente ou ajuste o perfil com octryx setup.",
        ),
        check(
            "isolamento configurado",
            os,
            format!(
                "lead {:?}, worker {:?}",
                cfg.policy.lead_sandbox, cfg.policy.worker_sandbox
            ),
            "Habilite a sandbox de SO no lead e no worker.",
        ),
        check(
            "limites",
            true,
            format!(
                "{} workers ({}), {} min ({}); modelo solicitado {}",
                cfg.run.max_concurrent,
                source("run.max_concurrent"),
                cfg.guardrails.max_minutes,
                source("guardrails.max_minutes"),
                profile.model.as_deref().unwrap_or("não informado")
            ),
            "",
        ),
    ];
    if args.cofre {
        octryx_client::settings::require_human()?;
        let state = super::vault::check(dir, &args.perfil);
        result.push(check("cofre",state=="vigente",state,"Desbloqueie o cofre ou renove com octryx cofre --perfil PERFIL guardar --ttl SEGUNDOS e revalide a equipe."));
    }
    Ok(result)
}
fn proposal(dir: &Path, value: &str, apply: bool) -> Result<String> {
    let command = value.trim();
    ensure!(
        !command.is_empty() && command.len() <= 300 && !value.chars().any(char::is_control),
        "esperado comando de uma linha"
    );
    let path = dir.join("octryx-playbook.md");
    let body = format!("# Verificação local\n\nValidação: {command}\n");
    if apply {
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        f.write_all(body.as_bytes())?;
        f.persist_noclobber(path)
            .context("não foi possível criar o playbook sem sobrescrever arquivos")?;
    }
    Ok(body)
}

pub fn run(args: Args, json: bool) -> Result<()> {
    let dir = root()?;
    let mut checks = vec![];
    let mut preview = None;
    if let Some(value) = &args.validacao {
        ensure!(
            args.somente != Some(Area::Equipe),
            "a proposta altera o projeto"
        );
        if args.aplicar {
            octryx_client::settings::require_human()?;
        }
        preview = Some(proposal(&dir, value, args.aplicar)?);
    }
    if args.somente != Some(Area::Projeto) {
        checks.extend(team(&dir, &args)?);
    }
    if args.somente != Some(Area::Equipe) {
        checks.extend(implementation(&dir));
    }
    let blocked = checks.iter().any(|c| c.estado == "bloqueado");
    if json {
        println!(
            "{}",
            serde_json::json!({"bloqueado":blocked,"verificacoes":checks,"proposta":preview,"aplicada":args.aplicar,"execucao_testada":false})
        );
    } else {
        if let Some(body) = preview {
            println!(
                "octryx-playbook.md · {}\n{body}",
                if args.aplicar { "criado" } else { "prévia" }
            )
        }
        for c in checks {
            println!(
                "{} · {} · {} {}",
                c.estado,
                c.item,
                c.evidencia.escape_debug(),
                c.proximo
            )
        }
        println!("A execução dos testes e o login do cliente ainda precisam de prova.");
    }
    ensure!(!blocked, "pré-requisitos obrigatórios pendentes");
    Ok(())
}
#[derive(Debug, clap::Args)]
pub struct Search {
    /// Caminho relativo à raiz da worktree. Pode ser repetido.
    #[arg(long, required = true)]
    fonte: Vec<String>,
    /// Restringir as fontes ao campo read da função escolhida.
    #[arg(long)]
    funcao: Option<String>,
    /// Caracteres de conteúdo por consulta.
    #[arg(long, default_value_t = 1200)]
    limite: u32,
    /// Caracteres de conteúdo no conjunto de consultas.
    #[arg(long, default_value_t = 4000)]
    teto: u32,
    #[arg(long)]
    repetir: bool,
    #[arg(required = true)]
    consultas: Vec<String>,
}
pub fn search(args: Search) -> Result<()> {
    ensure!(
        std::env::var_os("OCTRYX_SESSION_TOKEN").is_none()
            && std::env::var_os("OCTRYX_SESSION_ID").is_none(),
        "busca local reservada ao operador"
    );
    let dir = root()?;
    let allowed = if let Some(function) = args.funcao {
        let (cfg, _) = config(&dir)?;
        Some(
            cfg.functions
                .get(&function)
                .filter(|f| f.allow.iter().any(|a| a == "project.read"))
                .context("função sem autorização direta de leitura da worktree")?
                .read
                .clone(),
        )
    } else {
        None
    };
    let mut argv: Vec<std::ffi::OsString> = vec![
        "--raiz".into(),
        dir.clone().into(),
        format!("--teto={}", args.teto).into(),
        format!("--limite={}", args.limite).into(),
    ];
    for path in &args.fonte {
        let roots = allowed
            .as_deref()
            .unwrap_or_else(|| std::slice::from_ref(path));
        ensure!(
            super::workspace::within(&dir, Path::new(path), roots),
            "fonte fora do escopo"
        );
        argv.push(format!("--fonte={path}").into());
    }
    if args.repetir {
        argv.push("--repetir".into());
    }
    argv.push("--".into());
    argv.extend(args.consultas.into_iter().map(Into::into));
    super::local_python(
        "contexto",
        include_str!("../../../scripts/contexto.py"),
        argv,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn legacy_preview_apply_and_revalidate() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::write(d.join("README.md"), "Projeto").unwrap();
        let cmd = "touch should-not-run";
        proposal(d, cmd, false).unwrap();
        assert_eq!(project(d)[1].estado, "bloqueado");
        proposal(d, cmd, true).unwrap();
        assert_eq!(project(d)[1].estado, "verificado");
        assert!(!d.join("should-not-run").exists());
        assert!(proposal(d, "other", true).is_err());
        assert!(proposal(d, "x\ny", false).is_err());
    }
}

//! Configuração local do perfil strict e testes sem iniciar o daemon.

use crate::setup::{confirm, prompt, read_existing, require_human, save, section};
use anyhow::{Context, Result, bail, ensure};
use clap::{Subcommand, ValueEnum};
use octryx_adapters::{SandboxKind, SandboxSpec, expand_home_path, resolve_deny_read};
use octryx_core::{OctryxConfig, SandboxProfile, StrictConfig};
use octryx_netproxy::DomainRules;
use std::{env, fs, path::PathBuf, process::Stdio, time::Duration};
use toml_edit::{DocumentMut, value};

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Configura strict no projeto após mostrar e confirmar as permissões.
    Setup(Checks),
    /// Testa strict com HOME descartável, sem iniciar um agente.
    Check(Checks),
    /// Libera um caminho ou domínio para as próximas sessões strict.
    Allow {
        #[arg(value_enum)]
        kind: Grant,
        value: String,
    },
}

#[derive(Debug, clap::Args)]
struct Checks {
    /// Comando de shell escolhido pelo humano. Repita a opção para vários checks.
    #[arg(long = "check", value_name = "COMANDO")]
    commands: Vec<String>,
}

#[derive(Clone, Copy, ValueEnum, Debug, PartialEq, Eq)]
enum Grant {
    Read,
    Write,
    #[value(alias = "domains")]
    Domain,
}

struct Project {
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
}

fn render(doc: &DocumentMut, grants: &StrictConfig) -> Result<String> {
    let mut candidate = doc.clone();
    section(candidate.as_table_mut(), "policy")?["sandbox_profile"] = value("strict");
    let strict = section(section(candidate.as_table_mut(), "sandbox")?, "strict")?;
    for (key, values) in [
        ("read", &grants.read),
        ("write", &grants.write),
        ("domains", &grants.domains),
    ] {
        strict[key] = value(
            values
                .iter()
                .map(String::as_str)
                .collect::<toml_edit::Array>(),
        );
    }
    Ok(candidate.to_string())
}

fn preview(project: &Project, raw: &str) -> Result<OctryxConfig> {
    let cfg = OctryxConfig::preview(&project.root, &project.home, None, Some(raw))
        .map_err(anyhow::Error::msg)?
        .0;
    DomainRules::new(&cfg.sandbox.strict.domains)?;
    Ok(cfg)
}

// Permite reparar um strict incompleto sem substituir listas herdadas da configuração global.
fn complete(project: &Project, doc: &DocumentMut) -> Result<OctryxConfig> {
    let mut candidate = doc.clone();
    let inherited = preview(project, "")?.sandbox.strict;
    let strict = section(section(candidate.as_table_mut(), "sandbox")?, "strict")?;
    for (key, values) in [
        ("read", inherited.read),
        ("write", inherited.write),
        ("domains", inherited.domains),
    ] {
        if !strict.contains_key(key) {
            strict[key] = value(
                values
                    .iter()
                    .map(String::as_str)
                    .collect::<toml_edit::Array>(),
            );
        }
    }
    preview(project, &candidate.to_string())
}

fn path_for(project: &Project, raw: &str) -> Result<PathBuf> {
    let path = expand_home_path(raw, &project.home);
    ensure!(
        path.is_absolute() && !raw.chars().any(char::is_control),
        "use caminho absoluto ou ~/pasta"
    );
    let real = path
        .canonicalize()
        .context("caminho ausente ou inacessível")?;
    ensure!(
        !project.home.starts_with(&real) && !project.data.starts_with(&real),
        "raiz ampla demais para strict"
    );
    ensure!(
        real == path,
        "use o caminho real, sem links ou componentes relativos"
    );
    Ok(real)
}

fn suggestions(project: &Project) -> Vec<(&'static str, &'static str)> {
    let mut out = Vec::new();
    for (markers, path, why) in [
        (
            &["Cargo.toml"][..],
            "~/.cargo/registry",
            "Cargo lê dependências locais",
        ),
        (
            &["package.json"],
            "~/.npm/_cacache",
            "Node reutiliza pacotes do npm",
        ),
        (
            &[
                "build.gradle",
                "build.gradle.kts",
                "settings.gradle",
                "settings.gradle.kts",
            ],
            "~/.gradle/caches/modules-2",
            "Gradle lê módulos baixados",
        ),
        (
            &["pyproject.toml", "requirements.txt", "setup.py"],
            "~/.cache/pip/wheels",
            "Python lê wheels do pip",
        ),
        (
            &["go.mod", "go.work"],
            "~/go/pkg/mod",
            "Go lê módulos locais",
        ),
    ] {
        if markers.iter().any(|m| project.root.join(m).is_file())
            && path_for(project, path).is_ok_and(|p| p.is_dir())
        {
            out.push((path, why));
        }
    }
    out
}

fn show(grants: &StrictConfig) {
    println!(
        "Perfil strict para as próximas sessões\n  read = {:?}\n  write = {:?}\n  domains = {:?}",
        grants.read, grants.write, grants.domains
    );
}

fn confirm_path(input: &str) -> Result<()> {
    // A confirmação também protege caminhos sensíveis desconhecidos do Octryx.
    ensure!(
        prompt("Redigite o caminho exato para confirmar o acesso", "")? == input,
        "caminho não confirmado"
    );
    Ok(())
}

fn grant(project: &Project, grants: &mut StrictConfig, kind: Grant, input: String) -> Result<bool> {
    let list = match kind {
        Grant::Domain => {
            DomainRules::new([&input])?;
            &mut grants.domains
        }
        Grant::Read | Grant::Write => {
            let path = path_for(project, &input)?;
            if kind == Grant::Write {
                ensure!(path.is_dir(), "libere um diretório de escrita");
            }
            confirm_path(&input)?;
            if kind == Grant::Read {
                &mut grants.read
            } else {
                &mut grants.write
            }
        }
    };
    if list.contains(&input) {
        return Ok(false);
    }
    list.push(input);
    Ok(true)
}

pub(crate) async fn run(args: Args, data_dir: Option<PathBuf>) -> Result<()> {
    require_human()?;
    let project = Project {
        root: env::current_dir()?.canonicalize()?,
        home: env::home_dir().context("HOME ausente")?.canonicalize()?,
        data: std::path::absolute(crate::client::resolve_data_dir(data_dir)?)?,
    };
    let path = project.root.join("octryx.toml");
    let old = read_existing(&path)?;
    let raw = old.as_deref().unwrap_or_default();
    let doc = raw.parse::<DocumentMut>()?;
    let mut grants;
    let repeat = match args.action {
        Action::Check(checks) => {
            let cfg = preview(&project, raw)?;
            ensure!(
                cfg.policy.sandbox_profile == SandboxProfile::Strict,
                "configure strict com octryx sandbox setup"
            );
            show(&cfg.sandbox.strict);
            ensure!(
                check(&project, &cfg, &checks).await?,
                "um ou mais checks falharam"
            );
            return Ok(());
        }
        Action::Allow { kind, value } => {
            let cfg = preview(&project, raw)?;
            ensure!(
                cfg.policy.sandbox_profile == SandboxProfile::Strict,
                "configure strict com octryx sandbox setup"
            );
            grants = cfg.sandbox.strict;
            if !grant(&project, &mut grants, kind, value)? {
                println!("A permissão já está configurada.");
                return Ok(());
            }
            None
        }
        Action::Setup(checks) => {
            println!(
                "Strict restringe leituras ao projeto, sistema e caminhos autorizados. A rede dos agentes depende dos domínios liberados. Builds podem falhar até você ajustar as permissões."
            );
            if !confirm("Configurar strict neste projeto?")? {
                return Ok(());
            }
            grants = complete(&project, &doc)?.sandbox.strict;
            let cfg = preview(&project, &render(&doc, &grants)?)?;
            show(&grants);
            // Listas inativas em um projeto clonado não devem ganhar acesso só com "sim".
            if !preview(&project, raw)
                .is_ok_and(|c| c.policy.sandbox_profile == SandboxProfile::Strict)
            {
                for path in grants.read.iter().chain(&grants.write) {
                    path_for(&project, path)?;
                    eprintln!("Permissão preexistente para {path:?}.");
                    confirm_path(path)?;
                }
            }
            if !check(&project, &cfg, &checks).await? {
                eprintln!(
                    "Confira as recusas antes de liberar o mínimo necessário. Depois de ativar strict, use octryx sandbox allow read <caminho>, write <pasta> ou domain <domínio>."
                );
            }
            for (path, why) in suggestions(&project) {
                if !grants.read.iter().chain(&grants.write).any(|p| p == path)
                    && confirm(&format!("{why}. Permitir leitura de {path}?"))?
                {
                    grants.read.push(path.into());
                }
            }
            Some(checks)
        }
    };
    let updated = render(&doc, &grants)?;
    let cfg = preview(&project, &updated)?;
    show(&grants);
    if !confirm("Gravar estas permissões em octryx.toml?")? {
        return Ok(());
    }
    save(&path, old.as_deref(), &updated)?;
    println!("Configuração salva. As sessões em andamento mantêm o perfil anterior.");
    if let Some(checks) = repeat {
        ensure!(
            check(&project, &cfg, &checks).await?,
            "configuração salva, mas há checks com falha. Revise com octryx sandbox allow e octryx sandbox check"
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn isolated(spec: &SandboxSpec) -> Result<tokio::process::Command> {
    let mut child = tokio::process::Command::new("/usr/bin/sandbox-exec");
    child
        .arg("-p")
        .arg(octryx_adapters::generate_profile(spec)?);
    Ok(child)
}

#[cfg(target_os = "linux")]
fn isolated(spec: &SandboxSpec) -> Result<tokio::process::Command> {
    let helper = env::current_exe()?.with_file_name("octryx-sandbox");
    let mut child = tokio::process::Command::new(helper);
    let path = spec.workdir.with_file_name("rules.json");
    fs::write(
        &path,
        serde_json::to_vec(&octryx_adapters::generate_landlock_rules(spec)?)?,
    )?;
    child.arg("--rules").arg(path).arg("--");
    Ok(child)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn isolated(_: &SandboxSpec) -> Result<tokio::process::Command> {
    bail!("strict exige Seatbelt ou Landlock")
}

async fn diagnostics(mut stream: impl tokio::io::AsyncRead + Unpin) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut buf = [0; 4096];
    let mut out = Vec::new();
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > 16384 {
            out.drain(..out.len() - 16384);
        }
    }
}

async fn execute(mut command: tokio::process::Command, timeout: Duration) -> Result<bool> {
    use nix::{
        sys::signal::{Signal, killpg},
        unistd::Pid,
    };
    let mut child = command
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("não foi possível iniciar o sandbox do sistema")?;
    let group = Pid::from_raw(i32::try_from(child.id().context("processo encerrado")?)?);
    let stdout = child.stdout.take().context("stdout indisponível")?;
    let stderr = child.stderr.take().context("stderr indisponível")?;
    let result = tokio::time::timeout(timeout, async {
        tokio::try_join!(child.wait(), diagnostics(stdout), diagnostics(stderr))
    })
    .await;
    let _ = killpg(group, Signal::SIGKILL);
    let Ok(result) = result else {
        let _ = child.wait().await;
        bail!("check excedeu o limite de {}s", timeout.as_secs());
    };
    let (status, out, err) = result?;
    if !status.success() {
        eprintln!("Check encerrado com {status}. As mensagens do comando podem ser incompletas.");
        for bytes in [&out, &err] {
            let text = String::from_utf8_lossy(bytes);
            for line in text
                .lines()
                .rev()
                .take(6)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                eprintln!("  | {:?}", line.chars().take(300).collect::<String>());
            }
        }
    }
    Ok(status.success())
}

async fn check(project: &Project, cfg: &OctryxConfig, checks: &Checks) -> Result<bool> {
    #[cfg(target_os = "linux")]
    eprintln!(
        "Atenção! No Linux o Landlock bloqueia apenas conexões e escuta TCP. UDP e sockets locais não são bloqueados."
    );
    #[cfg(target_os = "macos")]
    eprintln!("Os checks rodam com rede bloqueada pelo Seatbelt.");
    eprintln!(
        "HOME temporário e projeto somente leitura. A escrita dos checks fica restrita ao ambiente descartável."
    );
    let temp = tempfile::Builder::new()
        .prefix("octryx-check-")
        .tempdir_in("/tmp")?;
    let base = temp.path().canonicalize()?;
    let scratch = base.join("work");
    fs::create_dir(&scratch)?;
    let outside = base.join("outside");
    fs::write(&outside, "private")?;
    let grants = &cfg.sandbox.strict;
    let mut strict_read = vec![project.root.clone()];
    for raw in grants.read.iter().chain(&grants.write) {
        strict_read.push(path_for(project, raw)?);
    }
    let mut deny = resolve_deny_read(
        SandboxKind::Checks,
        &project.home,
        None,
        &[],
        &cfg.policy.sandbox_deny_read,
        &[],
    );
    deny.extend(octryx_adapters::default_deny_read(&project.home));
    deny.extend([
        project.data.clone(),
        project.home.join("Library/Keychains"),
        project.root.join(".git"),
    ]);
    let spec = SandboxSpec {
        kind: SandboxKind::Checks,
        workdir: scratch.clone(),
        git: None,
        lead_git: None,
        home: project.home.clone(),
        tmp_dirs: vec![],
        state_dirs: vec![],
        extra_writable: vec![],
        deny_read: deny,
        deny_network: true,
        data_dir: project.data.clone(),
        strict: true,
        proxy_port: None,
        cache_dir: Some(scratch.clone()),
        project_scope: None,
        strict_read,
    };
    let wrapper = || -> Result<_> {
        let mut cmd = isolated(&spec)?;
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("HOME", &scratch)
            .env("TMPDIR", &scratch)
            .env("CARGO_TARGET_DIR", scratch.join("target"))
            .env("GOCACHE", scratch.join("go-build"))
            .current_dir(&project.root)
            .args(["/bin/sh", "-c"]);
        Ok(cmd)
    };
    let mut probe = wrapper()?;
    probe
        .args([
            r#"set -e
        echo ok > "$HOME/probe"
        if ( : < "$1" ) 2>/dev/null; then exit 10; fi
        if ( : > "$1" ) 2>/dev/null; then exit 11; fi"#,
            "probe",
        ])
        .arg(outside);
    ensure!(
        execute(probe, Duration::from_secs(10)).await?,
        "o teste de isolamento falhou. Nenhum comando do projeto foi executado"
    );
    println!("Isolamento verificado com arquivos descartáveis.");
    if checks.commands.is_empty() {
        println!("Para testar o projeto, use octryx sandbox check --check 'comando'.");
    }
    let mut ok = true;
    for (i, raw) in checks.commands.iter().enumerate() {
        ensure!(!raw.trim().is_empty(), "check vazio");
        let mut cmd = wrapper()?;
        cmd.arg(raw);
        println!("Check {} de {}", i + 1, checks.commands.len());
        ok &= execute(
            cmd,
            Duration::from_secs(u64::from(cfg.checks.timeout_seconds.clamp(1, 600))),
        )
        .await?;
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Project) {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = Project {
            root: base.join("project"),
            home: base.join("home"),
            data: base.join("state"),
        };
        for p in [&project.home, &project.root, &project.data] {
            fs::create_dir(p).unwrap();
        }
        (temp, project)
    }

    #[test]
    fn setup_repairs_incomplete_strict_and_preserves_comments_and_global_limits() {
        let (_tmp, project) = fixture();
        let global = OctryxConfig::global_path(&project.home);
        fs::create_dir_all(global.parent().unwrap()).unwrap();
        fs::write(global, "sandbox.strict.domains = ['example.org']").unwrap();
        let raw = "# keep\n[checks]\ntimeout_seconds = 12\n[policy]\nsandbox_profile='strict'\n";
        assert!(preview(&project, raw).is_err());
        let doc = raw.parse::<DocumentMut>().unwrap();
        let mut grants = complete(&project, &doc).unwrap().sandbox.strict;
        let updated = render(&doc, &grants).unwrap();
        assert!(updated.contains("# keep"));
        let cfg = preview(&project, &updated).unwrap();
        assert_eq!(cfg.sandbox.strict.domains, ["example.org"]);
        assert_eq!(cfg.checks.timeout_seconds, 12);
        grants.domains.push("other.example.org".into());
        assert!(preview(&project, &render(&doc, &grants).unwrap()).is_err());
    }

    #[test]
    fn suggests_only_project_specific_caches_and_skips_symlinks() {
        let (_tmp, p) = fixture();
        for path in [
            ".cargo/registry",
            ".npm/_cacache",
            ".gradle/caches/modules-2",
            ".cache/pip/wheels",
            "go/pkg/mod",
            ".ssh",
        ] {
            fs::create_dir_all(p.home.join(path)).unwrap();
        }
        assert!(suggestions(&p).is_empty());
        for manifest in [
            "Cargo.toml",
            "package.json",
            "settings.gradle.kts",
            "requirements.txt",
            "go.mod",
        ] {
            fs::write(p.root.join(manifest), "").unwrap();
        }
        assert_eq!(suggestions(&p).len(), 5);
        let registry = p.home.join(".cargo/registry");
        fs::remove_dir(&registry).unwrap();
        std::os::unix::fs::symlink(p.home.join(".ssh"), registry).unwrap();
        let paths = suggestions(&p);
        assert_eq!(paths.len(), 4);
        assert!(
            paths
                .iter()
                .all(|(path, _)| !path.contains(".ssh") && !path.contains(".cargo"))
        );
        for invalid in ["/", "~", "relative", "~/.cargo/registry"] {
            assert!(path_for(&p, invalid).is_err());
        }
    }

    #[test]
    fn domain_grants_validate_before_saving_and_deduplicate() {
        let (_tmp, p) = fixture();
        let mut grants = StrictConfig::default();
        for invalid in ["*", "*.com", "https://example.org", ""] {
            assert!(grant(&p, &mut grants, Grant::Domain, invalid.into()).is_err());
        }
        assert!(grant(&p, &mut grants, Grant::Domain, "example.org".into()).unwrap());
        assert!(!grant(&p, &mut grants, Grant::Domain, "example.org".into()).unwrap());
        assert_eq!(grants.domains, ["example.org"]);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn checks_run_with_disposable_home_and_read_only_project() {
        let (_tmp, p) = fixture();
        let cfg = preview(
            &p,
            &render(&DocumentMut::new(), &StrictConfig::default()).unwrap(),
        )
        .unwrap();
        let checks = Checks {
            commands: vec![
                r#"test -f "$HOME/probe" && test -z "$USER" && echo test > "$TMPDIR/out""#.into(),
            ],
        };
        assert!(check(&p, &cfg, &checks).await.unwrap());
        let checks = Checks {
            commands: vec!["echo denied > unexpected".into()],
        };
        assert!(!check(&p, &cfg, &checks).await.unwrap());
        assert!(!p.root.join("unexpected").exists());
        assert!(!p.home.join("probe").exists());
    }
}

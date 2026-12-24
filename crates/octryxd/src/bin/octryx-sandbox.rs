#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = run() {
        eprintln!("octryx-sandbox: {error}");
        std::process::exit(70);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("octryx-sandbox: Landlock está disponível somente no Linux");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn run() -> Result<(), Box<dyn std::error::Error>> {
    use landlock::{
        ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset,
        RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    };
    use std::os::unix::process::CommandExt;

    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--probe")) {
        if args.next().is_some() {
            return Err("--probe não aceita argumentos adicionais".into());
        }
        if let Some(abi) = octryxd::landlock::landlock_abi() {
            println!("landlock abi>={abi}");
            return Ok(());
        }
        return Err("Landlock ABI 2 indisponível".into());
    }
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--rules")) {
        return Err("uso: octryx-sandbox --rules <arquivo> -- <programa> [args...]".into());
    }
    let rules_path = args.next().ok_or("faltou arquivo de regras")?;
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--")) {
        return Err("faltou -- antes do programa".into());
    }
    let program = args.next().ok_or("faltou programa")?;
    let command_args: Vec<_> = args.collect();
    let rules: octryx_adapters::LandlockRules =
        serde_json::from_slice(&std::fs::read(rules_path)?)?;
    if rules.version != 1 {
        return Err(format!("versão de regras não suportada: {}", rules.version).into());
    }
    if !octryxd::landlock::landlock_abi().is_some_and(|abi| abi >= 2) {
        return Err("kernel não oferece Landlock ABI 2 ou superior".into());
    }
    if rules.proxy_port == Some(0) || (rules.proxy_port.is_some() && !rules.deny_network) {
        return Err("regras de proxy TCP inválidas".into());
    }
    if rules.deny_network && !octryxd::landlock::landlock_supports_tcp() {
        return Err(
            "kernel não oferece Landlock ABI 4 ou superior (necessário para bloquear TCP)".into(),
        );
    }
    for path in &rules.write_dirs {
        std::fs::create_dir_all(path)?;
    }

    let abi = ABI::V5;
    let access = AccessFs::from_all(abi) & !AccessFs::IoctlDev;
    let mut ruleset = Ruleset::default().handle_access(access)?.create()?;
    // Um caminho listado pode sumir entre a geração das regras e aqui (arquivo temporário). Como
    // as regras só liberam, pular o que não existe mais nunca amplia o acesso.
    let open_rule = |path: &std::path::Path| match PathFd::new(path) {
        Ok(fd) => Ok(Some(fd)),
        Err(_) if matches!(path.try_exists(), Ok(false)) => Ok(None),
        Err(error) => Err(error),
    };
    for path in &rules.read {
        let Some(fd) = open_rule(path)? else {
            continue;
        };
        let mut rights = AccessFs::from_read(abi);
        if !path.is_dir() {
            rights &= AccessFs::from_file(abi);
        }
        ruleset = ruleset.add_rule(PathBeneath::new(fd, rights))?;
    }
    for path in &rules.write_dirs {
        let Some(fd) = open_rule(path)? else {
            continue;
        };
        ruleset = ruleset.add_rule(PathBeneath::new(fd, access))?;
    }
    for path in &rules.write_files {
        let Some(fd) = open_rule(path)? else {
            continue;
        };
        ruleset = ruleset.add_rule(PathBeneath::new(fd, access & AccessFs::from_file(abi)))?;
    }
    let status = ruleset.restrict_self()?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err("Landlock não foi aplicado".into());
    }
    if rules.deny_network {
        // Ruleset separado para não alterar o CompatLevel usado nas regras de arquivos.
        let mut network = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)?
            .create()?;
        if let Some(port) = rules.proxy_port {
            network = network.add_rule(landlock::NetPort::new(port, AccessNet::ConnectTcp))?;
        }
        let net_status = network.restrict_self()?;
        if net_status.ruleset != RulesetStatus::FullyEnforced {
            return Err("restrição de rede TCP do Landlock não foi aplicada".into());
        }
    }
    let error = std::process::Command::new(&program)
        .args(&command_args)
        .exec();
    Err(format!("exec de {:?} falhou: {error}", program).into())
}

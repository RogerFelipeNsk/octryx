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
        ABI, Access, AccessFs, PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
        RulesetStatus,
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
    for path in &rules.write_dirs {
        std::fs::create_dir_all(path)?;
    }

    let abi = ABI::V5;
    let access = AccessFs::from_all(abi) & !AccessFs::IoctlDev;
    let mut ruleset = Ruleset::default().handle_access(access)?.create()?;
    for path in &rules.read {
        let mut rights = AccessFs::from_read(abi);
        if path.is_file() {
            rights &= AccessFs::from_file(abi);
        }
        ruleset = ruleset.add_rule(PathBeneath::new(PathFd::new(path)?, rights))?;
    }
    for path in &rules.write_dirs {
        ruleset = ruleset.add_rule(PathBeneath::new(PathFd::new(path)?, access))?;
    }
    for path in &rules.write_files {
        ruleset = ruleset.add_rule(PathBeneath::new(
            PathFd::new(path)?,
            access & AccessFs::from_file(abi),
        ))?;
    }
    let status = ruleset.restrict_self()?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err("Landlock não foi aplicado".into());
    }
    let error = std::process::Command::new(&program)
        .args(&command_args)
        .exec();
    Err(format!("exec de {:?} falhou: {error}", program).into())
}

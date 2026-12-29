//! Atualiza apenas instalações identificadas pelo instalador de releases.
mod download;

use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::{ControlClient, SystemPingResult, resolve_data_dir};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MARKER: &str = ".octryx-release";
const BACKUP: &str = ".octryx-backup";
const PENDING: &str = ".octryx-pending";
const BINS: &[&str] = &[
    "octryxd",
    #[cfg(target_os = "linux")]
    "octryx-sandbox",
    "octryx",
];

fn target() -> Result<String> {
    let os = match std::env::consts::OS {
        "macos" => "apple-darwin",
        "linux" if cfg!(target_env = "gnu") => "unknown-linux-gnu",
        _ => bail!("plataforma sem pacote compatível"),
    };
    let arch = std::env::consts::ARCH;
    ensure!(
        matches!(arch, "aarch64" | "x86_64"),
        "arquitetura sem pacote compatível"
    );
    Ok(format!("{arch}-{os}"))
}

fn version(s: &str) -> Result<[u64; 3]> {
    let mut numbers = [0; 3];
    let mut parts = s.split('.');
    for n in &mut numbers {
        let part = parts.next().context("versão incompleta")?;
        *n = part.parse()?;
        ensure!(n.to_string() == part, "versão inválida");
    }
    ensure!(parts.next().is_none(), "esperada versão estável");
    Ok(numbers)
}

fn latest() -> Result<String> {
    let output = Command::new("curl")
        .args([
            "-q",
            "-fsSLI",
            "--proto",
            "=https",
            "--max-time",
            "8",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
            "https://github.com/RogerFelipeNsk/octryx/releases/latest",
        ])
        .output()?;
    ensure!(
        output.status.success(),
        "falha de rede ao consultar a última versão"
    );
    let url = String::from_utf8(output.stdout)?;
    let tag = url
        .trim()
        .rsplit_once("/releases/tag/v")
        .context("release inválida")?
        .1;
    version(tag)?;
    Ok(tag.to_owned())
}

pub(super) fn diagnose(daemon: &str) {
    if daemon != VERSION {
        eprintln!(
            "Aviso: CLI v{VERSION} e daemon v{daemon} divergem. Reinicie o daemon quando terminar as sessões."
        );
    }
    if std::env::var("OCTRYX_UPDATE_NOTIFY").as_deref() == Ok("1")
        && let Ok(tag) = latest()
        && version(&tag).ok() > version(VERSION).ok()
    {
        eprintln!("Octryx v{tag} disponível. Execute octryx update.");
    }
}

fn regular(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "arquivo irregular: {}",
        path.display()
    );
    Ok(())
}

fn files() -> impl Iterator<Item = &'static str> {
    BINS.iter().copied().chain([MARKER])
}

fn hashes(dir: &Path) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    for name in files() {
        let file = dir.join(name);
        regular(&file)?;
        result.extend_from_slice(download::hash_file(&file)?.as_bytes());
    }
    Ok(result)
}

fn link_set(from: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to)?;
    for name in files() {
        regular(&from.join(name))?;
        fs::hard_link(from.join(name), to.join(name))?;
    }
    Ok(())
}

fn replace(from: &Path, to: &Path) -> Result<()> {
    for name in files() {
        fs::rename(from.join(name), to.join(name)).with_context(|| format!("troca de {name}"))?;
    }
    Ok(())
}

fn prepare(dir: &Path, tag: &str, target: &str) -> Result<PathBuf> {
    let archive = download::download(dir, tag, target)?;
    let package = format!("octryx-v{tag}-{target}");
    let stage = dir.join("stage");
    fs::create_dir(&stage)?;
    // Só escreve nomes fixos. Nenhum caminho ou link do tar é materializado.
    for bin in BINS {
        let path = stage.join(bin);
        let output = File::create_new(&path)?;
        let status = Command::new("tar")
            .arg("-xOzf")
            .arg(&archive)
            .arg(format!("{package}/{bin}"))
            .stdout(output.try_clone()?)
            .status()?;
        ensure!(
            status.success() && output.metadata()?.len() > 0,
            "pacote inválido ou incompleto: {bin}"
        );
        output.set_permissions(fs::Permissions::from_mode(0o755))?;
        output.sync_all()?;
    }
    fs::write(stage.join(MARKER), tag)?;
    Ok(stage)
}

async fn health(installed: &Path, work: &Path, tag: &str) -> Result<()> {
    // Testa os mesmos inodes em uma pasta privada. O caminho público permanece
    // bloqueado por PENDING até a conclusão do ping.
    let dir = work.join("probe");
    link_set(installed, &dir)?;
    for bin in ["octryx", "octryxd"] {
        let out = Command::new(dir.join(bin)).arg("--version").output()?;
        ensure!(
            out.status.success() && String::from_utf8(out.stdout)?.trim() == format!("{bin} {tag}"),
            "versão incorreta de {bin}"
        );
    }
    #[cfg(target_os = "linux")]
    ensure!(
        Command::new(dir.join("octryx-sandbox"))
            .arg("--probe")
            .output()?
            .status
            .success(),
        "falha no sandbox Linux"
    );
    let data = tempfile::tempdir_in("/tmp")?;
    let mut child = Command::new(dir.join("octryxd"))
        .arg("--data-dir")
        .arg(data.path())
        .current_dir(data.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let result = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            ensure!(
                child.try_wait()?.is_none(),
                "daemon encerrou durante a inicialização"
            );
            if let Ok(mut client) = ControlClient::connect(data.path()).await {
                let ping: SystemPingResult =
                    serde_json::from_value(client.call("system.ping", Value::Null).await?)?;
                ensure!(
                    ping.version == tag && ping.pid == child.id(),
                    "daemon incompatível"
                );
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let _ = child.kill();
    child.wait()?;
    result.context("tempo esgotado ao iniciar daemon")?
}

fn verified_backup(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata().context("backup ausente")?.is_dir(),
        "backup irregular"
    );
    regular(&path.join("hashes"))?;
    ensure!(
        hashes(path)? == fs::read(path.join("hashes"))?,
        "backup alterado"
    );
    let tag = fs::read_to_string(path.join(MARKER))?.trim().to_owned();
    version(&tag)?;
    Ok(tag)
}

async fn install(dir: &Path, work: &Path, source: &Path, tag: &str) -> Result<()> {
    let pending = dir.join(PENDING);
    let backup = dir.join(BACKUP);
    let snapshot = work.join("snapshot");
    let restore = work.join("restore");
    let staged = work.join("new");
    link_set(source, &staged)?;
    link_set(dir, &snapshot)?;
    fs::write(snapshot.join("hashes"), hashes(&snapshot)?)?;
    // Reserva os links de volta antes da primeira troca, inclusive em disco cheio.
    link_set(&snapshot, &restore)?;
    fs::rename(snapshot, &pending)?;
    let result = async {
        replace(&staged, dir)?;
        health(dir, work, tag).await?;
        if backup.try_exists()? {
            verified_backup(&backup)?;
            fs::rename(&backup, work.join("old"))?;
        }
        fs::rename(&pending, &backup)?;
        Ok::<_, anyhow::Error>(())
    }
    .await;
    if let Err(error) = result {
        replace(&restore, dir)
            .with_context(|| format!("{error:#}; restauração incompleta, use octryx rollback"))?;
        fs::rename(pending, work.join("failed"))?;
        return Err(error.context("conjunto anterior restaurado"));
    }
    Ok(())
}

// Sondagem informativa. A troca ainda precisa obter todos os locks de forma exclusiva.
fn lock_busy(path: &Path) -> Option<bool> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = match File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) if file.metadata().ok()?.is_file() => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
        _ => return None,
    };
    match file.try_lock() {
        Ok(()) => Some(false),
        Err(std::fs::TryLockError::WouldBlock) => Some(true),
        Err(_) => None,
    }
}

fn lock(path: &Path, message: &str) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)?;
    file.try_lock().context(message.to_owned())?;
    Ok(file)
}

// Apenas um daemon da própria instalação pode liberar o lock. Não enviar
// sinais a PIDs, não iniciar daemon e nunca recorrer ao kill switch.
async fn release_idle_lock(data: &Path, dir: &Path) -> Result<()> {
    let path = data.join("octryxd.lock");
    if lock_busy(&path) != Some(true) {
        return Ok(());
    }
    let Some(expected) = octryx_core::api::executable_identity(&dir.join("octryxd")) else {
        return Ok(());
    };
    let request = async {
        let mut client = ControlClient::connect(data).await?;
        let ping: SystemPingResult =
            serde_json::from_value(client.call("system.ping", Value::Null).await?)?;
        if ping.exe_id.as_ref() != Some(&expected) {
            return Ok(false);
        }
        let reply = client
            .call(octryx_core::api::METHOD_SYSTEM_STOP_IDLE, json!({}))
            .await?;
        Ok::<_, anyhow::Error>(reply["stopping"] == true)
    };
    if matches!(
        tokio::time::timeout(Duration::from_secs(2), request).await,
        Ok(Ok(true))
    ) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while lock_busy(&path) == Some(true) || lock_busy(&dir.join("octryxd")) == Some(true) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .context("troca adiada, aguardando liberação do daemon ocioso")?;
    }
    Ok(())
}

pub(super) async fn run(
    data: Option<PathBuf>,
    json: bool,
    check: bool,
    rollback: bool,
) -> Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let dir = exe.parent().context("diretório da CLI")?;
    let target = target()?;
    let managed = || {
        regular(&dir.join(MARKER)).is_ok()
            && fs::read_to_string(dir.join(MARKER)).is_ok_and(|s| s.trim() == VERSION)
            && exe == dir.join("octryx")
    };
    let origin = if managed() { "release" } else { "externa" };
    let pending = dir.join(PENDING);
    ensure!(
        rollback || check || !pending.try_exists()?,
        "troca interrompida, execute octryx rollback"
    );
    let next = if rollback { None } else { Some(latest()?) };
    if let Some(tag) = &next {
        let available = version(tag)? > version(VERSION)?;
        if check || !available {
            let writable = tempfile::tempfile_in(dir).is_ok();
            let daemon_lock = resolve_data_dir(data.clone())
                .ok()
                .and_then(|d| lock_busy(&d.join("octryxd.lock")));
            let binary_lock = lock_busy(&dir.join("octryxd"));
            if json {
                println!(
                    "{}",
                    json!({"current":VERSION,"latest":tag,"available":available,"target":target,"origin":origin,"directory":dir,"writable":writable,"daemon_lock":daemon_lock,"binary_lock":binary_lock})
                );
            } else {
                println!(
                    "CLI v{VERSION}, última v{tag}, {target}, origem {origin}, {} (gravável: {writable})",
                    dir.display()
                );
                if daemon_lock == Some(true) || binary_lock == Some(true) {
                    eprintln!(
                        "Troca bloqueada pelo daemon. Confira octryx sessions e octryx runs antes de atualizar."
                    );
                }
            }
            return Ok(());
        }
    }
    ensure!(
        managed() || dir.join(PENDING).try_exists()?,
        "instalação externa ou antiga, use o instalador de releases"
    );
    let _guard = lock(
        &dir.join(".octryx-update.lock"),
        "outra atualização em andamento",
    )?;
    let interrupted = pending.try_exists()?;
    ensure!(
        !interrupted || rollback,
        "troca interrompida, execute octryx rollback"
    );
    ensure!(
        managed() || interrupted,
        "instalação externa ou antiga, use o instalador de releases"
    );
    let work =
        tempfile::tempdir_in(dir).context("sem espaço ou diretório sem permissão de escrita")?;
    let data = resolve_data_dir(data)?;
    fs::create_dir_all(&data)?;
    // Sondagem sem efeitos colaterais antes do download. A exclusão efetiva
    // continua sendo adquirida após a preparação, pois outra sessão pode iniciar.
    let data_busy = lock_busy(&data.join("octryxd.lock")) == Some(true);
    ensure!(
        !data_busy || data.join("octryxd.sock").try_exists()?,
        "troca adiada: daemon ativo mesmo sem sessões. Confira octryx status"
    );
    ensure!(
        data_busy || lock_busy(&dir.join("octryxd")) != Some(true),
        "troca adiada: daemon ativo nesta instalação"
    );
    let (tag, source) = if interrupted {
        (verified_backup(&pending)?, pending.clone())
    } else {
        match next {
            Some(tag) => {
                let source = prepare(work.path(), &tag, &target)?;
                (tag, source)
            }
            None => {
                let backup = dir.join(BACKUP);
                (verified_backup(&backup)?, backup)
            }
        }
    };
    release_idle_lock(&data, dir).await?;
    let _daemon = lock(
        &data.join("octryxd.lock"),
        "troca adiada: daemon ativo mesmo sem sessões. Confira octryx sessions e octryx runs. Pause as execuções e, quando for seguro encerrar todas as sessões, use octryx stop --all e repita a operação",
    )?;
    // O daemon mantém um lock compartilhado no próprio binário, mesmo com outro --data-dir.
    let daemon_path = dir.join("octryxd");
    regular(&daemon_path)?;
    let executable = File::open(daemon_path)?;
    executable
        .try_lock()
        .context("troca adiada: daemon ativo nesta instalação")?;
    if interrupted {
        let restore = work.path().join("restore");
        link_set(&pending, &restore)?;
        replace(&restore, dir)?;
        // Uma interrupção anterior à primeira troca pode manter o mesmo inode.
        drop(executable);
        health(dir, work.path(), &tag).await?;
        fs::rename(pending, work.path().join("recovered"))?;
    } else {
        install(dir, work.path(), &source, &tag).await?;
    }
    if !rollback
        && let Err(e) = File::options()
            .write(true)
            .create_new(true)
            .open(data.join(crate::runtime::VERIFY))
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        eprintln!("Verificação no próximo lançamento indisponível · {e}");
    }
    if json {
        println!("{}", json!({"installed":tag,"rollback":rollback}));
    } else {
        println!("Octryx v{tag} instalado e verificado.");
    }
    Ok(())
}

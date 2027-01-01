//! Mesmas verificações e gravação atômica para a CLI e o Desktop.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use tempfile::NamedTempFile;

pub fn require_human() -> Result<()> {
    let env = crate::SandboxEnv::from_process();
    ensure!(
        !env.codex_sandbox
            && !env.octryx_session
            && std::env::var_os("OCTRYX_SESSION_ID").is_none()
            && !octryx_confinement::is_confined(std::process::id()),
        "somente o humano fora das sessões e do sandbox pode alterar a configuração"
    );
    Ok(())
}

pub fn read_existing(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => ensure!(
            meta.is_file(),
            "{} precisa ser um arquivo regular",
            path.display()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    Ok(Some(
        fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?,
    ))
}

/// Grava com permissão privada no mesmo diretório. Não segue links nem reutiliza backups.
pub fn save(path: &Path, old: Option<&str>, updated: &str) -> Result<()> {
    require_human()?;
    ensure!(
        read_existing(path)?.as_deref() == old,
        "configuração alterada durante o assistente, repita a operação"
    );
    if old == Some(updated) {
        return Ok(());
    }
    let dir = path.parent().context("diretório de configuração ausente")?;
    fs::create_dir_all(dir)?;
    let mut pending = NamedTempFile::new_in(dir)?;
    pending.write_all(updated.as_bytes())?;
    pending.as_file().sync_all()?;
    if let Some(old) = old {
        let mut backup = tempfile::Builder::new()
            .prefix(&format!(
                "{}.",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))
            .suffix(".bak")
            .tempfile_in(dir)?;
        backup.write_all(old.as_bytes())?;
        backup.as_file().sync_all()?;
        let (_, backup_path) = backup.keep()?;
        eprintln!("Cópia anterior em {}", backup_path.display());
        ensure!(
            read_existing(path)?.as_deref() == Some(old),
            "configuração alterada durante a gravação"
        );
        pending.persist(path)?;
    } else {
        pending.persist_noclobber(path)?;
    }
    Ok(())
}

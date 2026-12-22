//! Encerramento do processo `octryxd` no `octryx stop --all`.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// Pede o término do daemon com `SIGTERM` e espera ele liberar o lock do `data_dir`.
///
/// Feito pelo cliente para também derrubar daemons de versões anteriores. Nunca usa `SIGKILL`.
pub async fn terminate_daemon(data_dir: &Path, pid: u32) -> Result<()> {
    // 0 e 1 atingiriam o próprio grupo ou o init.
    let raw = i32::try_from(pid)
        .ok()
        .filter(|raw| *raw > 1)
        .with_context(|| format!("daemon informou um pid inválido ({pid})"))?;
    match kill(Pid::from_raw(raw), Signal::SIGTERM) {
        Ok(()) | Err(Errno::ESRCH) => {}
        Err(err) => bail!("sessões encerradas, mas falhou ao encerrar o daemon (pid {pid}): {err}"),
    }
    let lock_path = data_dir.join("octryxd.lock");
    let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
    while lock_is_held(&lock_path)? {
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "sessões encerradas, mas o daemon (pid {pid}) não terminou em {}s",
                STOP_TIMEOUT.as_secs()
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(())
}

fn lock_is_held(path: &Path) -> Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(err).with_context(|| format!("falha ao abrir '{}'", path.display()));
        }
    };
    match file.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("falha ao consultar '{}'", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_pids_that_would_hit_the_group_or_init() {
        let dir = tempfile::TempDir::new().unwrap();
        for pid in [0, 1, u32::MAX] {
            assert!(terminate_daemon(dir.path(), pid).await.is_err(), "{pid}");
        }
    }

    #[test]
    fn lock_is_held_only_while_someone_owns_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("octryxd.lock");
        assert!(!lock_is_held(&path).unwrap());
        let owner = File::create(&path).unwrap();
        owner.lock().unwrap();
        assert!(lock_is_held(&path).unwrap());
        drop(owner);
        assert!(!lock_is_held(&path).unwrap());
    }
}

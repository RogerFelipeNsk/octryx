use super::*;
use ring::{
    aead::{self, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};
use zeroize::Zeroizing;

fn cipher(key: &[u8]) -> Result<LessSafeKey> {
    Ok(LessSafeKey::new(
        UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| anyhow::anyhow!("chave inválida"))?,
    ))
}
fn seal(plain: &[u8], key: &[u8], scope: &str) -> Result<Vec<u8>> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow::anyhow!("aleatoriedade indisponível"))?;
    let mut buf = plain.to_vec();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(scope.as_bytes()),
            &mut buf,
        )
        .map_err(|_| anyhow::anyhow!("falha ao proteger o cache"))?;
    let mut out = nonce.to_vec();
    out.extend(buf);
    Ok(out)
}
fn open(buf: &mut [u8], key: &[u8], scope: &str) -> Result<State> {
    let (nonce, sealed) = buf.split_at_mut_checked(12).context("cache incompleto")?;
    let bytes = cipher(key)?
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).unwrap(),
            Aad::from(scope.as_bytes()),
            sealed,
        )
        .map_err(|_| anyhow::anyhow!("cache inválido ou chave indisponível"))?;
    Ok(serde_json::from_slice(bytes)?)
}

pub(super) fn run(
    address: &Path,
    current: &Path,
    data: &Path,
    req: Request,
) -> Result<serde_json::Value> {
    let provider = req.provider.clone();
    ensure!(
        provider != "local" || !matches!(req.operation, Action::Connect { .. }),
        "a fonte local não usa conector"
    );
    ensure!(
        valid_provider(&provider),
        "identificador de conector inválido"
    );
    let scope = digest(&(address.as_os_str().as_encoded_bytes(), &provider));
    let dir = data.join("boards").join(&scope);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    ensure!(
        !dir.is_symlink() && !data.join("boards").is_symlink(),
        "pasta de dados inválida"
    );
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("lock"))?;
    lock.try_lock()
        .context("sincronização em curso. Recarregue em instantes")?;
    let file = dir.join("state.v1");
    ensure!(!file.is_symlink(), "cache inválido");
    let namespace = digest(&dir.canonicalize()?.as_os_str().as_encoded_bytes());
    let mut key = None;
    let mut state = if file.try_exists()? {
        let mut buf = Zeroizing::new(fs::read(&file)?);
        if buf.starts_with(b"ENC1") {
            let secret = crate::credentials::cache_key(address, &namespace, false)?;
            let state = open(&mut buf[4..], &secret, &scope)?;
            key = Some(secret);
            state
        } else {
            let local: State = serde_json::from_slice(&buf)?;
            ensure!(
                local.connection.is_none() && local.cards.is_empty(),
                "cache sem proteção"
            );
            local
        }
    } else {
        State::default()
    };
    if (matches!(req.operation, Action::Connect { .. })
        || (matches!(req.operation, Action::Protect) && provider == "local"))
        && key.is_none()
        && req.version == Some(state.version)
    {
        key = Some(crate::credentials::cache_key(address, &namespace, true)?);
    }
    let save = |s: &State| -> Result<()> {
        let plain = Zeroizing::new(serde_json::to_vec(s)?);
        let mut f = tempfile::NamedTempFile::new_in(&dir)?;
        if let Some(key) = &key {
            f.write_all(b"ENC1")?;
            f.write_all(&seal(&plain, key, &scope)?)?;
        } else {
            f.write_all(&plain)?;
        }
        f.as_file().sync_all()?;
        f.persist(&file)?;
        fs::File::open(&dir)?.sync_all()?;
        Ok(())
    };
    if state.expire_cache(now()) {
        save(&state)?;
    }
    let marker = dir.join("project.json");
    if !marker.try_exists()? {
        let mut f = tempfile::NamedTempFile::new_in(&dir)?;
        f.write_all(&serde_json::to_vec(&(address, &provider))?)?;
        f.persist_noclobber(&marker)?;
    }
    let mut api = connector::Provider::new(&provider, current, data);
    let before = state.version;
    let remote = matches!(
        req.operation,
        Action::Connect { .. } | Action::Sync | Action::Publish { .. } | Action::Reconcile
    );
    let attempted = remote
        && req.version == Some(before)
        && state.retry_at <= now()
        && (matches!(req.operation, Action::Sync | Action::Reconcile)
            || matches!(req.operation, Action::Publish { .. }) && !state.stale);
    let res = state.execute(req, &mut api, save);
    let (calls, bytes, wait) = api.metrics();
    state.calls += calls;
    state.bytes += bytes;
    if res.is_err()
        && remote
        && (calls > 0 || attempted && state.connection.is_some())
        && state.retry_at <= now()
    {
        state.failures = (state.failures + 1).min(8);
        let jitter = i64::from(uuid::Uuid::new_v4().as_bytes()[0] % 4);
        state.retry_at = now().saturating_add(wait.max((1 << state.failures) + jitter));
        state.stale = true;
        state.cursor = None;
        state.seen.clear();
        state.version += 1;
    }
    if before != state.version && (state.connection.is_some() || !remote) {
        save(&state)?;
    }
    let mut out = res?;
    out["encrypted"] = key.is_some().into();
    out["provider"] = provider.into();
    out["calls"] = state.calls.into();
    out["bytes"] = state.bytes.into();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_cache_is_bound_to_the_project() {
        let key = [8; 32];
        let raw = serde_json::to_vec(&State::default()).unwrap();
        let mut saved = seal(&raw, &key, "project").unwrap();
        assert!(!saved.windows(7).any(|w| w == b"version"));
        assert!(open(&mut saved.clone(), &key, "project").is_ok());
        assert!(open(&mut saved.clone(), &key, "other").is_err());
        saved[14] ^= 1;
        assert!(open(&mut saved, &key, "project").is_err());
    }
}

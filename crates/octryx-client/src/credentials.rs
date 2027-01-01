//! Credenciais do operador. Não há RPC de exportação nem fallback em arquivo.
#[cfg(any(test, not(target_os = "macos")))]
use anyhow::Context;
use anyhow::{Result, ensure};
use sha2::{Digest, Sha256};
use std::{io::Read, path::Path};
use zeroize::Zeroizing;

const SERVICE: &str = "dev.octryx.profile.v1";
const MAX: usize = 4096;
fn account(root: &Path, name: &str) -> String {
    let mut h = Sha256::new();
    h.update(root.as_os_str().as_encoded_bytes());
    h.update([0]);
    h.update(name);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

trait Store {
    fn get(&self, id: &str) -> Result<Zeroizing<Vec<u8>>>;
    fn put(&self, id: &str, value: &[u8]) -> Result<()>;
    fn remove(&self, id: &str) -> Result<()>;
}
struct Native;
#[cfg(target_os = "macos")]
impl Store for Native {
    fn get(&self, id: &str) -> Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(
            security_framework::passwords::get_generic_password(SERVICE, id)?,
        ))
    }
    fn put(&self, id: &str, value: &[u8]) -> Result<()> {
        Ok(security_framework::passwords::set_generic_password(
            SERVICE, id, value,
        )?)
    }
    fn remove(&self, id: &str) -> Result<()> {
        Ok(security_framework::passwords::delete_generic_password(
            SERVICE, id,
        )?)
    }
}
#[cfg(not(target_os = "macos"))]
impl Native {
    fn call(&self, verb: &str, id: &str, input: Option<&[u8]>) -> Result<Zeroizing<Vec<u8>>> {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let mut cmd = Command::new("/usr/bin/secret-tool");
        cmd.arg(verb);
        if input.is_some() {
            cmd.args(["--label", "Octryx"]);
        }
        let mut child = cmd
            .args(["service", SERVICE, "account", id])
            .stdin(Stdio::piped())
            .stderr(Stdio::null())
            .stdout(if input.is_some() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .spawn()?;
        let write = if let Some(bytes) = input {
            child.stdin.take().context("stdin")?.write_all(bytes)
        } else {
            drop(child.stdin.take());
            Ok(())
        };
        let out = child.wait_with_output()?;
        let data = Zeroizing::new(out.stdout);
        write?;
        ensure!(out.status.success(), "Secret Service indisponível");
        Ok(data)
    }
}
#[cfg(not(target_os = "macos"))]
impl Store for Native {
    fn get(&self, id: &str) -> Result<Zeroizing<Vec<u8>>> {
        self.call("lookup", id, None)
    }
    fn put(&self, id: &str, value: &[u8]) -> Result<()> {
        self.call("store", id, Some(value))?;
        Ok(())
    }
    fn remove(&self, id: &str) -> Result<()> {
        self.call("clear", id, None)?;
        Ok(())
    }
}

fn save(store: &impl Store, id: &str, mut input: impl Read, expires: i64) -> Result<()> {
    let mut buf = Zeroizing::new(Vec::with_capacity(MAX + 32));
    buf.extend_from_slice(format!("{expires}:").as_bytes());
    let prefix = buf.len();
    input
        .by_ref()
        .take((MAX + 3) as u64)
        .read_to_end(&mut buf)?;
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
    }
    let secret = &buf[prefix..];
    ensure!(
        (1..=MAX).contains(&secret.len()) && secret.iter().all(u8::is_ascii_graphic),
        "esperada uma credencial ASCII em uma única linha"
    );
    store.put(id, &buf).map_err(|_| {
        anyhow::anyhow!(
            "cofre indisponível. Desbloqueie o Keychain ou habilite secret-tool e Secret Service"
        )
    })
}

fn status(store: &impl Store, id: &str, now: i64) -> &'static str {
    let Ok(buf) = store.get(id) else {
        return "ausente_ou_bloqueado";
    };
    let Some((ttl, secret)) = std::str::from_utf8(&buf)
        .ok()
        .and_then(|s| s.split_once(':'))
    else {
        return "invalida";
    };
    match ttl.parse::<i64>() {
        Ok(exp) if exp <= now => "expirada",
        Ok(_)
            if !secret.is_empty()
                && secret.len() <= MAX
                && secret.as_bytes().iter().all(u8::is_ascii_graphic) =>
        {
            "vigente"
        }
        _ => "invalida",
    }
}

pub fn check(root: &Path, profile: &str) -> &'static str {
    status(
        &Native,
        &account(root, profile),
        chrono::Utc::now().timestamp(),
    )
}

pub fn store(root: &Path, profile: &str, ttl: u32, input: impl Read) -> Result<()> {
    crate::settings::require_human()?;
    save(
        &Native,
        &account(root, profile),
        input,
        chrono::Utc::now().timestamp() + i64::from(ttl),
    )
}
pub fn revoke(root: &Path, profile: &str) -> Result<()> {
    crate::settings::require_human()?;
    Native
        .remove(&account(root, profile))
        .map_err(|_| anyhow::anyhow!("confira o cofre e o perfil antes de tentar novamente"))
}
pub(crate) fn monday(root: &Path) -> Result<Zeroizing<String>> {
    let buf = Native
        .get(&account(root, "@monday"))
        .map_err(|_| anyhow::anyhow!("desbloqueie o cofre e configure a credencial monday"))?;
    let (exp, key) = std::str::from_utf8(&buf)
        .ok()
        .and_then(|s| s.split_once(':'))
        .ok_or_else(|| anyhow::anyhow!("credencial inválida"))?;
    ensure!(
        exp.parse::<i64>().unwrap_or_default() > chrono::Utc::now().timestamp(),
        "credencial expirada. Renove o acesso ao monday"
    );
    ensure!(
        !key.is_empty() && key.as_bytes().iter().all(u8::is_ascii_graphic),
        "credencial inválida"
    );
    Ok(Zeroizing::new(key.to_owned()))
}

pub(crate) fn cache_key(root: &Path, namespace: &str, init: bool) -> Result<Zeroizing<Vec<u8>>> {
    use ring::rand::{SecureRandom, SystemRandom};
    let id = account(root, &format!("@internal:monday-cache:v1:{namespace}"));
    if init {
        let mut bytes = Zeroizing::new([0u8; 32]);
        SystemRandom::new()
            .fill(bytes.as_mut())
            .map_err(|_| anyhow::anyhow!("gerador indisponível"))?;
        let encoded = Zeroizing::new(bytes.iter().map(|v| format!("{v:02x}")).collect::<String>());
        Native
            .put(&id, encoded.as_bytes())
            .map_err(|_| anyhow::anyhow!("não foi possível proteger o cache no cofre"))?;
    }
    let raw = Native
        .get(&id)
        .map_err(|_| anyhow::anyhow!("desbloqueie o cofre para acessar o cache local"))?;
    ensure!(
        raw.len() == 64 && raw.iter().all(u8::is_ascii_hexdigit),
        "chave de cache inválida"
    );
    let mut bytes = Zeroizing::new(Vec::with_capacity(32));
    for pair in raw.as_chunks::<2>().0 {
        bytes.push(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashMap};
    #[derive(Default)]
    struct Fake(RefCell<HashMap<String, Vec<u8>>>);
    impl Store for Fake {
        fn get(&self, id: &str) -> Result<Zeroizing<Vec<u8>>> {
            Ok(Zeroizing::new(
                self.0.borrow().get(id).context("missing")?.clone(),
            ))
        }
        fn put(&self, id: &str, value: &[u8]) -> Result<()> {
            self.0.borrow_mut().insert(id.into(), value.into());
            Ok(())
        }
        fn remove(&self, id: &str) -> Result<()> {
            self.0.borrow_mut().remove(id);
            Ok(())
        }
    }
    #[test]
    fn isolated_expiry_recovery_and_revocation() {
        let s = Fake::default();
        let id = account(Path::new("/a"), "lead");
        save(&s, &id, "synthetic\n".as_bytes(), 10).unwrap();
        assert_eq!(status(&s, &id, 9), "vigente");
        for other in [
            account(Path::new("/b"), "lead"),
            account(Path::new("/a"), "qa"),
        ] {
            assert_eq!(status(&s, &other, 9), "ausente_ou_bloqueado");
        }
        assert_eq!(status(&s, &id, 10), "expirada");
        assert!(save(&s, &id, "x\ny".as_bytes(), 20).is_err());
        assert_eq!(status(&s, &id, 11), "expirada");
        save(&s, &id, "new".as_bytes(), 20).unwrap();
        assert_eq!(status(&s, &id, 11), "vigente");
        s.remove(&id).unwrap();
        assert_eq!(status(&s, &id, 11), "ausente_ou_bloqueado");
    }
}

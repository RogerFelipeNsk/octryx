use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

const REPO: &str = "RogerFelipeNsk/octryx";
const WORKFLOW: &str = "RogerFelipeNsk/octryx/.github/workflows/release.yml";
const MAX_TAR_BYTES: &str = "536870912";
const MAX_SHA_BYTES: &str = "4096";

/// Baixa o release, valida SHA-256 e a atestação de proveniência.
/// Retorna o caminho do tar validado, sem extrair. Falha fechado.
pub(super) fn download(dir: &Path, version: &str, target: &str) -> Result<PathBuf> {
    let name = format!("octryx-v{version}-{target}.tar.gz");
    let base = format!("https://github.com/{REPO}/releases/download/v{version}/{name}");
    let final_tar = dir.join(&name);
    let checksum = dir.join(format!("{name}.sha256"));
    fetch(&base, &final_tar, MAX_TAR_BYTES)?;
    fetch(&format!("{base}.sha256"), &checksum, MAX_SHA_BYTES)?;
    if read_expected(&checksum, &name)? != hash_file(&final_tar)? {
        bail!("checksum SHA-256 divergente");
    }
    attest(&final_tar, version)?;
    Ok(final_tar)
}

fn fetch(url: &str, out: &Path, max_bytes: &str) -> Result<()> {
    // `-q` precisa ser o primeiro argumento para ignorar o curlrc.
    let status = Command::new("curl")
        .arg("-q")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--proto-redir", "=https"])
        .args(["--tlsv1.2", "--max-redirs", "5"])
        .args(["--connect-timeout", "15", "--max-time", "300"])
        .args(["--max-filesize", max_bytes])
        .arg("--output")
        .arg(out)
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .status()
        .context("não foi possível executar o curl")?;
    if !status.success() {
        bail!("curl terminou com erro ({status}) ao acessar {url}");
    }
    Ok(())
}

fn read_expected(path: &Path, tar_name: &str) -> Result<String> {
    let texto = fs::read_to_string(path).context("arquivo .sha256 ilegível")?;
    let mut linhas = texto.lines().filter(|l| !l.trim().is_empty());
    let linha = linhas.next().context("arquivo .sha256 vazio")?;
    if linhas.next().is_some() {
        bail!("arquivo .sha256 com mais de uma entrada");
    }
    let mut partes = linha.split_whitespace();
    let hash = partes.next().context("arquivo .sha256 sem hash")?;
    if let Some(arq) = partes.next() {
        let arq = arq.trim_start_matches('*');
        let arq = arq.rsplit('/').next().unwrap_or(arq);
        if arq != tar_name || partes.next().is_some() {
            bail!("arquivo .sha256 refere-se a outro artefato: {arq}");
        }
    }
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("hash SHA-256 inválido no arquivo .sha256");
    }
    Ok(hash.to_ascii_lowercase())
}

pub(super) fn hash_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).context("não foi possível abrir o tar baixado")?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).context("falha ao ler o tar baixado")?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn attest(tar: &Path, version: &str) -> Result<()> {
    let out = Command::new("gh")
        .args(["attestation", "verify"])
        .arg(tar)
        .args(["--repo", REPO])
        .args(["--signer-workflow", WORKFLOW])
        .args(["--source-ref", &format!("refs/tags/v{version}")])
        .stdin(Stdio::null())
        .output()
        .context("não foi possível executar 'gh attestation verify' (gh instalado?)")?;
    if !out.status.success() {
        bail!(
            "verificação de atestação falhou ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

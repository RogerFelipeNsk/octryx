//! Hash de diff normalizado e assinatura de falha determinística (§14).

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::error::ChecksError;

const MAX_FAILURE_LINES: usize = 8;

/// Calcula o SHA-256 hexadecimal de `git diff <base_ref>..<commit>` com espaços normalizados.
pub fn compute_diff_hash(
    workdir: &Path,
    base_ref: &str,
    commit: &str,
) -> Result<String, ChecksError> {
    let raw_diff = git_diff_raw(workdir, base_ref, commit)?;
    Ok(hash_normalized_diff(&raw_diff))
}

/// Normaliza o texto de um diff e retorna o SHA-256 em hexadecimal minúsculo.
///
/// Ignora metadados voláteis (`index <blob>..<blob>`) e colapsa sequências de espaço em branco
/// para manter o hash estável diante de mudanças irrelevantes de espaçamento.
#[must_use]
pub fn hash_normalized_diff(raw_diff: &str) -> String {
    let normalized = raw_diff
        .replace("\r\n", "\n")
        .lines()
        .filter(|line| !is_git_index_line(line))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");

    sha256_hex(&normalized)
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn is_git_index_line(line: &str) -> bool {
    static INDEX_RE: OnceLock<Regex> = OnceLock::new();
    let re = INDEX_RE.get_or_init(|| {
        Regex::new(r"^index [0-9a-fA-F]+\.\.[0-9a-fA-F]+(\s+\d+)?$")
            .expect("regex de linha index válida")
    });
    re.is_match(line.trim())
}

/// Calcula a assinatura determinística (SHA-256 hex) de uma falha de check (§14):
/// nome do check + primeiras linhas do erro normalizadas, sem números de linha,
/// caminhos temporários e datas.
#[must_use]
pub fn failure_signature(check_name: &str, error_output: &str) -> String {
    let normalized_lines: Vec<String> = error_output
        .replace("\r\n", "\n")
        .lines()
        .map(normalize_failure_line)
        .filter(|l| !l.is_empty())
        .take(MAX_FAILURE_LINES)
        .collect();

    let mut canonical = check_name.trim().to_string();
    canonical.push('\n');
    canonical.push_str(&normalized_lines.join("\n"));

    sha256_hex(&canonical)
}

/// Normaliza uma linha de erro removendo timestamps, caminhos temporários e números de linha.
#[must_use]
pub fn normalize_failure_line(line: &str) -> String {
    struct Normalizers {
        iso_ts: Regex,
        date_only: Regex,
        time_only: Regex,
        macos_tmp: Regex,
        unix_tmp: Regex,
        home_dir: Regex,
        line_col: Regex,
        line_num: Regex,
        word_line: Regex,
        duration: Regex,
    }

    static NORM: OnceLock<Normalizers> = OnceLock::new();
    let n = NORM.get_or_init(|| Normalizers {
        iso_ts: Regex::new(
            r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\b",
        )
        .expect("regex iso_ts"),
        date_only: Regex::new(r"\b\d{4}-\d{2}-\d{2}\b").expect("regex date_only"),
        time_only: Regex::new(r"\b\d{2}:\d{2}:\d{2}(?:\.\d+)?\b").expect("regex time_only"),
        macos_tmp: Regex::new(r"(?:/private)?/var/folders/[^\s:'\x22()\[\]]+")
            .expect("regex macos_tmp"),
        unix_tmp: Regex::new(r"/tmp/[^\s:'\x22()\[\]]+").expect("regex unix_tmp"),
        home_dir: Regex::new(r"/(?:Users|home)/[A-Za-z0-9._-]+").expect("regex home_dir"),
        line_col: Regex::new(r":\d+:\d+").expect("regex line_col"),
        line_num: Regex::new(r":\d+\b").expect("regex line_num"),
        word_line: Regex::new(r"(?i)\b(line|linha)\s+\d+\b").expect("regex word_line"),
        duration: Regex::new(r"\b\d+(?:\.\d+)?(?:ms|s|m)\b").expect("regex duration"),
    });

    let s = n.iso_ts.replace_all(line, "<DATE>");
    let s = n.date_only.replace_all(&s, "<DATE>");
    let s = n.time_only.replace_all(&s, "<TIME>");
    let s = n.macos_tmp.replace_all(&s, "<TMP>");
    let s = n.unix_tmp.replace_all(&s, "<TMP>");
    let s = n.home_dir.replace_all(&s, "<HOME>");
    let s = n.line_col.replace_all(&s, ":<LINE>:<COL>");
    let s = n.line_num.replace_all(&s, ":<LINE>");
    let s = n.word_line.replace_all(&s, "$1 <LINE>");
    let s = n.duration.replace_all(&s, "<DUR>");
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Recusa referência vazia ou que o git leria como opção (começa com `-`).
pub fn validate_git_ref(label: &str, value: &str) -> Result<(), ChecksError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ChecksError::InvalidInput(format!(
            "{label} não pode ser vazio"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(ChecksError::InvalidInput(format!(
            "{label} inválido: '{trimmed}'"
        )));
    }
    Ok(())
}

pub(crate) fn git_diff_raw(
    workdir: &Path,
    base_ref: &str,
    commit: &str,
) -> Result<String, ChecksError> {
    validate_git_ref("base_ref", base_ref)?;
    validate_git_ref("commit", commit)?;
    let range = format!("{base_ref}..{commit}");
    let out = Command::new("git")
        .args([
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            &range,
        ])
        .current_dir(workdir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|source| ChecksError::SpawnFailed {
            command: format!("git diff {range}"),
            source,
        })?;
    if !out.status.success() {
        return Err(ChecksError::GitFailed {
            args: format!("diff {range}"),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

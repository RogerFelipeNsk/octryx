//! Varredura determinística de segredos e dados pessoais (D19, J3).
//!
//! O scanner do índice também verifica caminhos, formatos e artefatos privados.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;

use crate::error::ChecksError;

struct SensitivePatterns {
    rules: Vec<(&'static str, Regex)>,
    allow: Regex,
}

fn patterns() -> &'static SensitivePatterns {
    static PATTERNS: OnceLock<SensitivePatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let raw_rules: &[(&str, &str)] = &[
            ("email", r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"),
            ("home_macos", r"/Users/[A-Za-z0-9._-]+"),
            ("home_linux", r"/home/[A-Za-z0-9._-]+"),
            ("openai_key", r"sk-[A-Za-z0-9_-]{20,}"),
            ("anthropic_key", r"sk-ant-[A-Za-z0-9_-]{20,}"),
            ("github_token", r"(?:gh[pousr]_[A-Za-z0-9_]{30,}|github_pat_[A-Za-z0-9_]{20,})"),
            ("google_api_key", r"AIza[0-9A-Za-z_-]{30,}"),
            ("aws_access_key", r"(?:AKIA|ASIA)[0-9A-Z]{16}"),
            ("slack_token", r"xox[abprs]-[A-Za-z0-9-]{10,}"),
            ("private_key", r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
            ("bearer_token", r"[Bb]earer [A-Za-z0-9._-]{20,}"),
        ];
        let rules = raw_rules
            .iter()
            .map(|(name, pat)| (*name, Regex::new(pat).expect("regex sensível válida")))
            .collect();
        let allow = Regex::new(
            r"(^git@github\.com$|@example\.(com|org|net)|@users\.noreply\.github\.com|^/(Users|home)/(<|\.+$|example(/|$))|@anthropic\.com$)",
        )
        .expect("regex allowlist válida");
        SensitivePatterns { rules, allow }
    })
}

/// Faz a varredura dos `files` relativos a `workdir`.
///
/// Retorna achados no formato `arquivo:linha [tipo]` (sem expor o valor encontrado).
pub fn scan_sensitive_files(workdir: &Path, files: &[String]) -> Result<Vec<String>, ChecksError> {
    let pats = patterns();
    let mut findings = Vec::new();

    for rel in files {
        let full = workdir.join(rel);
        if !full.is_file() {
            continue;
        }
        let bytes = fs::read(&full)?;
        if is_binary(&bytes) {
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        for (idx, line) in text.lines().enumerate() {
            let line_num = idx + 1;
            for (name, regex) in &pats.rules {
                for m in regex.find_iter(line) {
                    if pats.allow.is_match(m.as_str()) {
                        continue;
                    }
                    findings.push(format!("{rel}:{line_num} [{name}]"));
                    break;
                }
            }
        }
    }

    Ok(findings)
}

/// Mascara ocorrências sensíveis não permitidas em textos livres (como `output_tail`).
#[must_use]
pub fn sanitize_text(input: &str) -> String {
    let pats = patterns();
    let mut out = input.to_string();
    for (name, regex) in &pats.rules {
        let replacement = format!("<redacted:[{name}]>");
        out = regex
            .replace_all(&out, |caps: &regex::Captures<'_>| {
                let matched = caps.get(0).map_or("", |m| m.as_str());
                if pats.allow.is_match(matched) {
                    matched.to_string()
                } else {
                    replacement.clone()
                }
            })
            .into_owned();
    }
    out
}

fn is_binary(bytes: &[u8]) -> bool {
    let check_len = bytes.len().min(8192);
    bytes[..check_len].contains(&0)
}

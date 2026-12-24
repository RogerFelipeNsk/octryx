//! Lista de domínios permitidos: compilação estrita e casamento por host e porta.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Erro de compilação de uma regra. A mensagem diz o que corrigir.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error("regra vazia")]
    Empty,
    #[error("regra `{0}`: curinga sozinho não é aceito")]
    BareWildcard(String),
    #[error("regra `{0}`: curinga sobre rótulo único (ex.: `*.com`) não é aceito")]
    WildcardTld(String),
    #[error("regra `{0}`: curinga só vale como prefixo `*.`")]
    WildcardPosition(String),
    #[error("regra `{0}`: não use esquema (`https://`), só o host")]
    Scheme(String),
    #[error("regra `{0}`: não use caminho, consulta ou `@`, só o host")]
    Path(String),
    #[error("regra `{0}`: espaço ou caractere de controle não é aceito")]
    Whitespace(String),
    #[error("regra `{0}`: nome fora de ASCII; use punycode (xn--)")]
    NonAscii(String),
    #[error("regra `{0}`: porta inválida")]
    Port(String),
    #[error("regra `{0}`: host inválido")]
    Host(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Pattern {
    /// Host exato (nome em minúsculas ou IP canônico).
    Exact(String),
    /// Sufixo com ponto inicial (`.exemplo.com`): subdomínios, não o próprio domínio.
    Suffix(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    pattern: Pattern,
    /// `None` vale para 80 e 443.
    port: Option<u16>,
}

/// Conjunto compilado de regras de domínio.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DomainRules {
    rules: Vec<Rule>,
}

impl DomainRules {
    /// Compila as regras; a primeira inválida aborta com erro.
    pub fn new<I, S>(rules: I) -> Result<Self, RuleError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let rules = rules
            .into_iter()
            .map(|r| parse_rule(r.as_ref()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { rules })
    }

    /// `host` já normalizado (minúsculas, sem ponto final; IP canônico sem colchetes).
    pub fn matches(&self, host: &str, port: u16) -> bool {
        self.rules.iter().any(|r| {
            let port_ok = match r.port {
                Some(p) => p == port,
                None => port == 80 || port == 443,
            };
            port_ok
                && match &r.pattern {
                    Pattern::Exact(h) => h == host,
                    Pattern::Suffix(s) => host.len() > s.len() && host.ends_with(s.as_str()),
                }
        })
    }
}

/// Normaliza e valida um nome de host (não IP): minúsculas, sem ponto final.
pub(crate) fn normalize_hostname(raw: &str) -> Option<String> {
    let h = raw.strip_suffix('.').unwrap_or(raw).to_ascii_lowercase();
    if h.is_empty() || h.len() > 253 {
        return None;
    }
    for label in h.split('.') {
        let ok = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !ok {
            return None;
        }
    }
    // Último rótulo numérico (`127.1`, `2130706433`) é forma legada de IP: recusa.
    let last = h.rsplit('.').next().unwrap_or("");
    if last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(h)
}

fn parse_rule(raw: &str) -> Result<Rule, RuleError> {
    let r = raw.to_string();
    if raw.is_empty() {
        return Err(RuleError::Empty);
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(RuleError::Whitespace(r));
    }
    if !raw.is_ascii() {
        return Err(RuleError::NonAscii(r));
    }
    if raw.contains("://") {
        return Err(RuleError::Scheme(r));
    }
    if raw.contains(['/', '?', '#', '@', '\\']) {
        return Err(RuleError::Path(r));
    }
    // Separa a porta; IPv6 exige colchetes.
    let (host, port) = if let Some(rest) = raw.strip_prefix('[') {
        let (inner, after) = rest
            .split_once(']')
            .ok_or_else(|| RuleError::Host(r.clone()))?;
        let port = match after {
            "" => None,
            p => Some(
                p.strip_prefix(':')
                    .ok_or_else(|| RuleError::Host(r.clone()))?,
            ),
        };
        (format!("[{inner}]"), port)
    } else {
        match raw.split_once(':') {
            None => (raw.to_string(), None),
            Some((h, p)) => (h.to_string(), Some(p)),
        }
    };
    let port = match port {
        None => None,
        Some(p) => {
            let ok = !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit());
            match p.parse::<u16>() {
                Ok(n) if ok && n != 0 => Some(n),
                _ => return Err(RuleError::Port(r)),
            }
        }
    };
    if host == "*" {
        return Err(RuleError::BareWildcard(r));
    }
    if let Some(rest) = host.strip_prefix("*.") {
        if rest.contains('*') {
            return Err(RuleError::WildcardPosition(r));
        }
        let rest_norm = normalize_hostname(rest).ok_or_else(|| RuleError::Host(r.clone()))?;
        if !rest_norm.contains('.') {
            return Err(RuleError::WildcardTld(r));
        }
        if rest_norm.parse::<Ipv4Addr>().is_ok() {
            return Err(RuleError::Host(r));
        }
        return Ok(Rule {
            pattern: Pattern::Suffix(format!(".{rest_norm}")),
            port,
        });
    }
    if host.contains('*') {
        return Err(RuleError::WildcardPosition(r));
    }
    // IP literal: só vale como regra exata, em forma canônica.
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        let ip: Ipv6Addr = inner.parse().map_err(|_| RuleError::Host(r))?;
        return Ok(Rule {
            pattern: Pattern::Exact(IpAddr::V6(ip).to_string()),
            port,
        });
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(Rule {
            pattern: Pattern::Exact(ip.to_string()),
            port,
        });
    }
    let name = normalize_hostname(&host).ok_or(RuleError::Host(r))?;
    Ok(Rule {
        pattern: Pattern::Exact(name),
        port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regras_recusadas() {
        let ruins = [
            "",
            "*",
            "*.com",
            "a.*.com",
            "*exemplo.com",
            "exemplo.*",
            "*.*.com",
            "https://exemplo.com",
            "exemplo.com/x",
            "exemplo.com/",
            "exemplo .com",
            " exemplo.com",
            "exemplo.com\n",
            "exemplo\u{0}.com",
            "exemplo\t.com",
            "exêmplo.com",
            "exemplo.com:0",
            "exemplo.com:99999",
            "exemplo.com:",
            "exemplo.com:abc",
            "a\x40exemplo.com",
            "exemplo.com?x",
            "::1",
            "[::1",
            "-a.com",
            "a..com",
            ".",
            "127.1",
            "*.1.2.3",
            "*.",
            "[nao-ip]",
        ];
        for r in ruins {
            assert!(DomainRules::new([r]).is_err(), "deveria recusar {r:?}");
        }
    }

    #[test]
    fn regras_aceitas_e_casamento() {
        let r = DomainRules::new([
            "Exemplo.COM.",
            "*.api.dev:8443",
            "93.184.216.34",
            "[2001:db8::1]:443",
        ])
        .unwrap();
        let casa = [
            ("exemplo.com", 443, true),
            ("exemplo.com", 80, true),
            ("exemplo.com", 8443, false),
            ("www.exemplo.com", 443, false),
            ("exemplo.com.evil.com", 443, false),
            ("evilexemplo.com", 443, false),
            ("x.api.dev", 8443, true),
            ("a.b.api.dev", 8443, true),
            ("api.dev", 8443, false),
            ("x.api.dev", 443, false),
            ("evilapi.dev", 8443, false),
            ("93.184.216.34", 80, true),
            ("93.184.216.35", 80, false),
            ("2001:db8::1", 443, true),
            ("2001:db8::1", 80, false),
        ];
        for (h, p, esperado) in casa {
            assert_eq!(r.matches(h, p), esperado, "{h}:{p}");
        }
    }

    #[test]
    fn lista_vazia_nega_tudo() {
        let r = DomainRules::new(Vec::<String>::new()).unwrap();
        assert!(!r.matches("exemplo.com", 443));
    }
}

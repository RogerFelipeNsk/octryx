//! Parser estrito do cabeçalho de requisição (só o necessário para o proxy).

use crate::rules::normalize_hostname;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Resposta de recusa já decidida: código, texto de status e corpo curto.
#[derive(Debug, Clone)]
pub(crate) struct Reject {
    pub code: u16,
    pub reason: &'static str,
    pub body: String,
}

pub(crate) fn bad_request(msg: &str) -> Reject {
    Reject {
        code: 400,
        reason: "Bad Request",
        body: format!("Requisição recusada: {msg}.\n"),
    }
}

/// Destino já normalizado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Authority {
    /// Nome em minúsculas sem ponto final, ou IP canônico sem colchetes.
    pub host: String,
    pub ip: Option<IpAddr>,
    pub port: u16,
}

impl Authority {
    /// Forma para o cabeçalho `Host` (colchetes em IPv6, porta só se não for a padrão).
    pub fn host_header(&self, default_port: u16) -> String {
        let h = if matches!(self.ip, Some(IpAddr::V6(_))) {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if self.port == default_port {
            h
        } else {
            format!("{h}:{}", self.port)
        }
    }
}

#[derive(Debug)]
pub(crate) enum Target {
    Connect(Authority),
    Http { auth: Authority, path: String },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Body {
    None,
    Length(u64),
    Chunked,
}

#[derive(Debug)]
pub(crate) struct Request {
    pub method: String,
    pub target: Target,
    /// Cabeçalhos a repassar (sem hop-by-hop, `Host` e `Proxy-Authorization`).
    pub headers: Vec<(String, String)>,
    pub proxy_auth: Option<String>,
    pub body: Body,
}

fn is_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

pub(crate) fn parse_authority(s: &str, default_port: Option<u16>) -> Result<Authority, Reject> {
    let err = || bad_request("destino inválido");
    if s.is_empty() || s.contains(['@', '/', '?', '#', '\\', '%']) {
        return Err(err());
    }
    let (host_part, port_part) = if let Some(rest) = s.strip_prefix('[') {
        let (inner, after) = rest.split_once(']').ok_or_else(err)?;
        let p = match after {
            "" => None,
            a => Some(a.strip_prefix(':').ok_or_else(err)?),
        };
        (format!("[{inner}]"), p)
    } else {
        match s.split_once(':') {
            None => (s.to_string(), None),
            Some((h, p)) => (h.to_string(), Some(p)),
        }
    };
    let port = match port_part {
        None => default_port.ok_or_else(err)?,
        Some(p) => {
            if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(err());
            }
            match p.parse::<u16>() {
                Ok(n) if n != 0 => n,
                _ => return Err(err()),
            }
        }
    };
    if let Some(inner) = host_part
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
    {
        let ip: Ipv6Addr = inner.parse().map_err(|_| err())?;
        return Ok(Authority {
            host: ip.to_string(),
            ip: Some(IpAddr::V6(ip)),
            port,
        });
    }
    if host_part.contains(['[', ']']) {
        return Err(err());
    }
    if let Ok(ip) = host_part.parse::<Ipv4Addr>() {
        return Ok(Authority {
            host: ip.to_string(),
            ip: Some(IpAddr::V4(ip)),
            port,
        });
    }
    let host = normalize_hostname(&host_part).ok_or_else(err)?;
    Ok(Authority {
        host,
        ip: None,
        port,
    })
}

/// Procura o fim do cabeçalho (`\r\n\r\n`) e devolve o tamanho total até ele.
pub(crate) fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

const HOP_BY_HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "upgrade",
    "transfer-encoding",
];

/// `raw` vai do início até o `\r\n\r\n` inclusive.
pub(crate) fn parse_request(raw: &[u8]) -> Result<Request, Reject> {
    for (i, &b) in raw.iter().enumerate() {
        let ok = match b {
            0 => return Err(bad_request("byte nulo")),
            b'\r' => raw.get(i + 1) == Some(&b'\n'),
            b'\n' => i > 0 && raw[i - 1] == b'\r',
            b'\t' => true,
            0x20..=0x7e => true,
            _ => false,
        };
        if !ok {
            return Err(bad_request("caractere inválido ou CR/LF solto"));
        }
    }
    let text = std::str::from_utf8(raw).map_err(|_| bad_request("cabeçalho não é ASCII"))?;
    let text = text
        .strip_suffix("\r\n\r\n")
        .ok_or_else(|| bad_request("cabeçalho incompleto"))?;
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("");
    let parts: Vec<&str> = first.split(' ').collect();
    let [method, target, version] = parts[..] else {
        return Err(bad_request("linha de requisição inválida"));
    };
    if !is_token(method) || target.is_empty() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(bad_request("linha de requisição inválida"));
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with([' ', '\t']) {
            return Err(bad_request("linha de cabeçalho dobrada"));
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| bad_request("cabeçalho sem `:`"))?;
        if !is_token(name) {
            return Err(bad_request("nome de cabeçalho inválido"));
        }
        headers.push((
            name.to_string(),
            value.trim_matches([' ', '\t']).to_string(),
        ));
    }
    let find = |n: &str| -> Vec<&str> {
        headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.as_str())
            .collect()
    };

    // Enquadramento do corpo: qualquer ambiguidade é recusada.
    let cls = find("content-length");
    let tes = find("transfer-encoding");
    if cls.len() > 1 {
        return Err(bad_request("Content-Length repetido"));
    }
    if !cls.is_empty() && !tes.is_empty() {
        return Err(bad_request("Content-Length junto de Transfer-Encoding"));
    }
    let body = if let Some(cl) = cls.first() {
        if cl.is_empty() || cl.len() > 18 || !cl.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad_request("Content-Length inválido"));
        }
        let n: u64 = cl
            .parse()
            .map_err(|_| bad_request("Content-Length inválido"))?;
        Body::Length(n)
    } else if !tes.is_empty() {
        if tes.len() > 1 || !tes[0].eq_ignore_ascii_case("chunked") {
            return Err(bad_request("Transfer-Encoding não suportado"));
        }
        Body::Chunked
    } else {
        Body::None
    };

    let hosts = find("host");
    if hosts.len() > 1 {
        return Err(bad_request("Host repetido"));
    }
    let host_hdr = hosts.first().map(|s| s.to_string());
    let auths = find("proxy-authorization");
    let proxy_auth = if auths.len() == 1 {
        Some(auths[0].to_string())
    } else {
        None
    };

    let (target, default_port) = if method.eq_ignore_ascii_case("CONNECT") {
        if body != Body::None || !cls.is_empty() {
            return Err(bad_request("CONNECT com corpo"));
        }
        (Target::Connect(parse_authority(target, None)?), 443)
    } else {
        let lower = target.to_ascii_lowercase();
        if lower.starts_with("https://") {
            return Err(bad_request("use CONNECT para HTTPS"));
        }
        if !lower.starts_with("http://") {
            return Err(bad_request("só aceito URL absoluta http:// ou CONNECT"));
        }
        let rest = &target[7..];
        if rest.contains('#') {
            return Err(bad_request("fragmento no alvo"));
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let auth = parse_authority(&rest[..end], Some(80))?;
        let path = match &rest[end..] {
            "" => "/".to_string(),
            p if p.starts_with('?') => format!("/{p}"),
            p => p.to_string(),
        };
        (Target::Http { auth, path }, 80)
    };
    let auth = match &target {
        Target::Connect(a) | Target::Http { auth: a, .. } => a,
    };
    if let Some(h) = host_hdr {
        let hv = parse_authority(&h, Some(default_port))?;
        if hv != *auth {
            return Err(bad_request("Host diverge do destino da requisição"));
        }
    }

    // Tokens listados em `Connection` também são hop-by-hop.
    let extra: Vec<String> = find("connection")
        .iter()
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let headers = headers
        .into_iter()
        .filter(|(k, _)| {
            let k = k.to_ascii_lowercase();
            k != "host"
                && k != "content-length"
                && !HOP_BY_HOP.contains(&k.as_str())
                && !extra.contains(&k)
        })
        .collect();
    Ok(Request {
        method: method.to_string(),
        target,
        headers,
        proxy_auth,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Request, Reject> {
        parse_request(s.as_bytes())
    }

    #[test]
    fn absoluto_ok() {
        let r = p("GET http://Exemplo.com./a?b=1 HTTP/1.1\r\nHost: exemplo.com\r\nProxy-Connection: keep-alive\r\nX-A: 1\r\n\r\n").unwrap();
        let Target::Http { auth, path } = r.target else {
            panic!()
        };
        assert_eq!(auth.host, "exemplo.com");
        assert_eq!(path, "/a?b=1");
        assert_eq!(r.headers, vec![("X-A".to_string(), "1".to_string())]);
    }

    #[test]
    fn ambiguos() {
        let h = "Host: exemplo.com\r\n";
        let casos = [
            format!(
                "GET http://exemplo.com/ HTTP/1.1\r\n{h}Content-Length: 1\r\nContent-Length: 1\r\n\r\n"
            ),
            format!(
                "POST http://exemplo.com/ HTTP/1.1\r\n{h}Content-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n"
            ),
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{h}X: a\r\n b\r\n\r\n"),
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{h}X: a\rb\r\n\r\n"),
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{h}X: a\nb\r\n\r\n"),
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{h}X: a\0b\r\n\r\n"),
            format!("GET http://u:p\x40exemplo.com/ HTTP/1.1\r\n{h}\r\n"),
            "GET http://exemplo.com/ HTTP/1.1\r\nHost: outro.com\r\n\r\n".to_string(),
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{h}Content-Length: -1\r\n\r\n"),
            format!(
                "GET http://exemplo.com/ HTTP/1.1\r\n{h}Transfer-Encoding: gzip, chunked\r\n\r\n"
            ),
            format!("GET  http://exemplo.com/ HTTP/1.1\r\n{h}\r\n"),
            "GET http://127.1/ HTTP/1.1\r\n\r\n".to_string(),
        ];
        for c in casos {
            assert_eq!(p(&c).unwrap_err().code, 400, "{c:?}");
        }
    }
}

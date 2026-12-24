//! Servidor do proxy: autenticação, política de destino, túnel e HTTP absoluto.

use crate::http::{self, Authority, Body, Reject, Request, Target};
use crate::ip::is_forbidden;
use crate::rules::DomainRules;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Resolve um nome em endereços. O proxy chama uma única vez por conexão.
pub trait Resolver: Send + Sync + 'static {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFut<'a, io::Result<Vec<IpAddr>>>;
}

/// Abre a conexão TCP para um endereço que já passou na checagem de faixa.
pub trait Connector: Send + Sync + 'static {
    fn connect(&self, addr: SocketAddr) -> BoxFut<'_, io::Result<TcpStream>>;
}

/// Resolvedor do sistema.
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> BoxFut<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host, port)).await?;
            Ok(addrs.map(|a| a.ip()).collect())
        })
    }
}

/// Conector TCP direto.
pub struct TcpConnector;

impl Connector for TcpConnector {
    fn connect(&self, addr: SocketAddr) -> BoxFut<'_, io::Result<TcpStream>> {
        Box::pin(TcpStream::connect(addr))
    }
}

/// Chamado uma vez por host e sessão quando um domínio fora da lista é pedido.
/// Deve ser rápido (ex.: enviar num canal): roda na tarefa da conexão.
pub type DeniedFn = Arc<dyn Fn(&str, &str, u16) + Send + Sync>;

/// Credencial de uma sessão. Nunca aparece em `Debug`.
pub struct Credential(String);

impl Credential {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credential(<oculta>)")
    }
}

/// Limites do proxy.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    max_header: usize,
    header_timeout: Duration,
    connect_timeout: Duration,
    max_conns: usize,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            max_header: 16 * 1024,
            header_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(15),
            max_conns: 256,
        }
    }
}

impl ProxyConfig {
    /// Só para testes: encurta os prazos e o limite de conexões por sessão.
    #[doc(hidden)]
    pub fn for_test(header: Duration, connect: Duration, max_conns: usize) -> Self {
        Self {
            header_timeout: header,
            connect_timeout: connect,
            max_conns,
            ..Self::default()
        }
    }
}

struct SessionState {
    credential: String,
    rules: Arc<DomainRules>,
    /// Descartar o emissor derruba as conexões da sessão.
    kill: watch::Sender<bool>,
    conns: Arc<AtomicUsize>,
    denied: HashSet<String>,
}

struct Shared {
    sessions: Mutex<HashMap<String, SessionState>>,
    cfg: ProxyConfig,
    resolver: Arc<dyn Resolver>,
    connector: Arc<dyn Connector>,
    on_denied: DeniedFn,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionState>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Handle do proxy. Descartar (ou `shutdown()`) encerra o listener e todas as conexões.
pub struct NetProxy {
    port: u16,
    shared: Arc<Shared>,
    _stop: watch::Sender<bool>,
}

impl std::fmt::Debug for NetProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetProxy")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl NetProxy {
    /// Sobe o proxy com resolvedor e conector do sistema.
    pub async fn start(cfg: ProxyConfig, on_denied: DeniedFn) -> io::Result<Self> {
        Self::start_with(
            cfg,
            Arc::new(SystemResolver),
            Arc::new(TcpConnector),
            on_denied,
        )
        .await
    }

    /// Sobe o proxy com resolvedor e conector injetados. A checagem de faixa de IP
    /// acontece sempre, antes do conector.
    pub async fn start_with(
        cfg: ProxyConfig,
        resolver: Arc<dyn Resolver>,
        connector: Arc<dyn Connector>,
        on_denied: DeniedFn,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            sessions: Mutex::new(HashMap::new()),
            cfg,
            resolver,
            connector,
            on_denied,
        });
        let (stop_tx, stop_rx) = watch::channel(false);
        let sh = shared.clone();
        tokio::spawn(accept_loop(listener, sh, stop_rx));
        Ok(Self {
            port,
            shared,
            _stop: stop_tx,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Registra a sessão (substitui e derruba uma anterior com o mesmo id).
    pub fn register(&self, session_id: &str, rules: DomainRules) -> Credential {
        let credential = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let (kill, _) = watch::channel(false);
        let st = SessionState {
            credential: credential.clone(),
            rules: Arc::new(rules),
            kill,
            conns: Arc::new(AtomicUsize::new(0)),
            denied: HashSet::new(),
        };
        self.shared.lock().insert(session_id.to_string(), st);
        tracing::debug!(session = session_id, "sessão registrada no proxy");
        Credential(credential)
    }

    /// Remove a sessão e derruba os túneis abertos dela.
    pub fn unregister(&self, session_id: &str) {
        let old = self.shared.lock().remove(session_id);
        if old.is_some() {
            tracing::debug!(session = session_id, "sessão removida do proxy");
        }
    }

    /// Troca as regras; vale para conexões novas. `false` se a sessão não existe.
    pub fn update_rules(&self, session_id: &str, rules: DomainRules) -> bool {
        match self.shared.lock().get_mut(session_id) {
            Some(s) => {
                s.rules = Arc::new(rules);
                true
            }
            None => false,
        }
    }

    /// Para o listener e todas as conexões.
    pub fn shutdown(self) {}
}

async fn accept_loop(listener: TcpListener, shared: Arc<Shared>, mut stop: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            _ = stop.changed() => return,
            acc = listener.accept() => {
                let Ok((stream, _)) = acc else {
                    // Ex.: sem descritores livres. A espera evita um laço ocupando a CPU.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let sh = shared.clone();
                let mut stop = stop.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = stop.changed() => {}
                        _ = handle(stream, sh) => {}
                    }
                });
            }
        }
    }
}

async fn respond<W: AsyncWrite + Unpin>(w: &mut W, rej: &Reject, extra: &str) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
        rej.code,
        rej.reason,
        rej.body.len()
    );
    let _ = w.write_all(head.as_bytes()).await;
    let _ = w.write_all(rej.body.as_bytes()).await;
    let _ = w.shutdown().await;
}

fn rej(code: u16, reason: &'static str, body: &str) -> Reject {
    Reject {
        code,
        reason,
        body: format!("{body}\n"),
    }
}

/// Lê até o fim do cabeçalho. Devolve o cabeçalho e os bytes que vieram depois.
async fn read_head(s: &mut TcpStream, cfg: &ProxyConfig) -> Result<(Vec<u8>, Vec<u8>), Reject> {
    let fut = async {
        let mut buf: Vec<u8> = Vec::with_capacity(1024);
        let mut chunk = [0u8; 2048];
        loop {
            if let Some(end) = http::find_head_end(&buf) {
                if end > cfg.max_header {
                    return Err(rej(
                        431,
                        "Request Header Fields Too Large",
                        "Cabeçalho grande demais",
                    ));
                }
                let rest = buf.split_off(end);
                return Ok((buf, rest));
            }
            if buf.len() > cfg.max_header {
                return Err(rej(
                    431,
                    "Request Header Fields Too Large",
                    "Cabeçalho grande demais",
                ));
            }
            match s.read(&mut chunk).await {
                Ok(0) | Err(_) => return Err(http::bad_request("conexão encerrada no cabeçalho")),
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    };
    match tokio::time::timeout(cfg.header_timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err(rej(
            408,
            "Request Timeout",
            "Tempo esgotado esperando o cabeçalho",
        )),
    }
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Comparação em tempo constante (o tamanho vazaria, mas as credenciais têm tamanho fixo).
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&left, &right) in a.iter().zip(b) {
        diff |= left ^ right;
    }
    std::hint::black_box(diff) == 0
}

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Authed {
    session: String,
    rules: Arc<DomainRules>,
    kill: watch::Receiver<bool>,
    _guard: ConnGuard,
}

enum Auth {
    Refused,
    Busy,
    Ok(Authed),
}

fn authenticate(shared: &Shared, header: Option<&str>) -> Auth {
    let given = header
        .and_then(|h| {
            let (scheme, v) = h.split_once(' ')?;
            scheme
                .eq_ignore_ascii_case("basic")
                .then(|| b64_decode(v.trim()))?
        })
        .unwrap_or_default();
    let sessions = shared.lock();
    // Percorre todas as sessões sem sair no primeiro acerto.
    let mut found: Option<&String> = None;
    for (id, s) in sessions.iter() {
        let expected = format!("octryx:{}", s.credential);
        if ct_eq(&given, expected.as_bytes()) {
            found = Some(id);
        }
    }
    let Some(id) = found else {
        return Auth::Refused;
    };
    let s = &sessions[id];
    if s.conns.fetch_add(1, Ordering::SeqCst) >= shared.cfg.max_conns {
        s.conns.fetch_sub(1, Ordering::SeqCst);
        return Auth::Busy;
    }
    Auth::Ok(Authed {
        session: id.clone(),
        rules: s.rules.clone(),
        kill: s.kill.subscribe(),
        _guard: ConnGuard(s.conns.clone()),
    })
}

async fn handle(mut client: TcpStream, shared: Arc<Shared>) {
    let (head, rest) = match read_head(&mut client, &shared.cfg).await {
        Ok(v) => v,
        Err(r) => return respond(&mut client, &r, "").await,
    };
    let req = match http::parse_request(&head) {
        Ok(r) => r,
        Err(r) => return respond(&mut client, &r, "").await,
    };
    let mut authed = match authenticate(&shared, req.proxy_auth.as_deref()) {
        Auth::Ok(a) => a,
        Auth::Refused => {
            let r = rej(
                407,
                "Proxy Authentication Required",
                "Autenticação do proxy necessária",
            );
            return respond(
                &mut client,
                &r,
                "Proxy-Authenticate: Basic realm=\"octryx\"\r\n",
            )
            .await;
        }
        Auth::Busy => {
            let r = rej(503, "Service Unavailable", "Conexões demais nesta sessão");
            return respond(&mut client, &r, "").await;
        }
    };
    let mut kill = authed.kill.clone();
    tokio::select! {
        _ = kill.changed() => {}
        _ = serve(client, rest, req, &mut authed, &shared) => {}
    }
}

async fn serve(
    mut client: TcpStream,
    rest: Vec<u8>,
    req: Request,
    authed: &mut Authed,
    shared: &Shared,
) {
    let auth = match &req.target {
        Target::Connect(a) | Target::Http { auth: a, .. } => a.clone(),
    };
    let session = authed.session.clone();
    if !authed.rules.matches(&auth.host, auth.port) {
        let first = shared.lock().get_mut(&session).is_some_and(|s| {
            s.denied.len() < 64 && s.denied.insert(format!("{}:{}", auth.host, auth.port))
        });
        tracing::debug!(session = %session, host = %auth.host, port = auth.port, "domínio fora da lista");
        if first {
            (shared.on_denied)(&session, &auth.host, auth.port);
        }
        let r = rej(
            403,
            "Forbidden",
            &format!(
                "Acesso a {} bloqueado: o domínio não está na lista permitida. O humano foi avisado; não tente contornar.",
                auth.host
            ),
        );
        return respond(&mut client, &r, "").await;
    }
    let forbidden = rej(
        403,
        "Forbidden",
        "Destino proibido: endereço interno ou reservado.",
    );
    let upstream = match connect_upstream(shared, &auth).await {
        Ok(u) => u,
        Err(Connect::Forbidden) => {
            tracing::debug!(session = %session, host = %auth.host, "destino em faixa proibida");
            return respond(&mut client, &forbidden, "").await;
        }
        Err(Connect::Timeout) => {
            let r = rej(
                504,
                "Gateway Timeout",
                "Tempo esgotado conectando ao destino",
            );
            return respond(&mut client, &r, "").await;
        }
        Err(Connect::Failed) => {
            let r = rej(502, "Bad Gateway", "Falha ao conectar ao destino");
            return respond(&mut client, &r, "").await;
        }
    };
    tracing::debug!(session = %session, host = %auth.host, port = auth.port, "conexão liberada");
    match req.target {
        Target::Connect(_) => tunnel(client, upstream, rest).await,
        Target::Http {
            auth: ref a,
            ref path,
        } => {
            let head = build_head(&req.method, path, a, &req);
            forward_http(client, upstream, rest, head, req.body).await;
        }
    }
}

enum Connect {
    Forbidden,
    Timeout,
    Failed,
}

/// Resolve uma vez, valida todos os endereços e conecta só neles.
async fn connect_upstream(shared: &Shared, a: &Authority) -> Result<TcpStream, Connect> {
    let fut = async {
        let ips = match a.ip {
            Some(ip) => vec![ip],
            None => shared
                .resolver
                .resolve(&a.host, a.port)
                .await
                .map_err(|_| Connect::Failed)?,
        };
        if ips.is_empty() {
            return Err(Connect::Failed);
        }
        // Um endereço proibido recusa a conexão inteira (DNS com resposta mista).
        if ips.iter().any(|ip| is_forbidden(*ip)) {
            return Err(Connect::Forbidden);
        }
        // Cada endereço recebe uma fatia do prazo: um IPv6 sem rota não impede o IPv4.
        let slice = shared.cfg.connect_timeout / ips.len().clamp(1, 3) as u32;
        let mut timed_out = false;
        for ip in ips {
            let connect = shared.connector.connect(SocketAddr::new(ip, a.port));
            match tokio::time::timeout(slice, connect).await {
                Ok(Ok(s)) => {
                    let _ = s.set_nodelay(true);
                    return Ok(s);
                }
                Ok(Err(_)) => {}
                Err(_) => timed_out = true,
            }
        }
        Err(if timed_out {
            Connect::Timeout
        } else {
            Connect::Failed
        })
    };
    match tokio::time::timeout(shared.cfg.connect_timeout, fut).await {
        Ok(r) => r,
        Err(_) => Err(Connect::Timeout),
    }
}

/// Túnel nos dois sentidos; o meio fechamento de um lado chega ao outro.
async fn tunnel(mut client: TcpStream, mut up: TcpStream, rest: Vec<u8>) {
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    if !rest.is_empty() && up.write_all(&rest).await.is_err() {
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut up).await;
}

fn build_head(method: &str, path: &str, a: &Authority, req: &Request) -> Vec<u8> {
    let mut h = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\n",
        a.host_header(80)
    );
    for (k, v) in &req.headers {
        h.push_str(k);
        h.push_str(": ");
        h.push_str(v);
        h.push_str("\r\n");
    }
    match req.body {
        Body::None => {}
        Body::Length(n) => h.push_str(&format!("Content-Length: {n}\r\n")),
        Body::Chunked => h.push_str("Transfer-Encoding: chunked\r\n"),
    }
    h.push_str("Connection: close\r\n\r\n");
    h.into_bytes()
}

async fn forward_http(client: TcpStream, up: TcpStream, rest: Vec<u8>, head: Vec<u8>, body: Body) {
    let (cr, mut cw) = client.into_split();
    let (mut ur, mut uw) = up.into_split();
    if uw.write_all(&head).await.is_err() {
        return;
    }
    let mut reader = BufReader::new(io::Cursor::new(rest).chain(cr));
    let body_fut = async {
        match body {
            Body::None => Ok(()),
            Body::Length(n) => {
                let c = tokio::io::copy(&mut (&mut reader).take(n), &mut uw).await?;
                if c == n {
                    Ok(())
                } else {
                    Err(io::ErrorKind::UnexpectedEof.into())
                }
            }
            Body::Chunked => forward_chunked(&mut reader, &mut uw).await,
        }
    };
    {
        let resp_fut = tokio::io::copy(&mut ur, &mut cw);
        tokio::pin!(body_fut, resp_fut);
        let mut body_done = false;
        loop {
            tokio::select! {
                r = &mut body_fut, if !body_done => {
                    if r.is_err() { return; }
                    body_done = true;
                }
                _ = &mut resp_fut => break,
            }
        }
    }
    let _ = cw.shutdown().await;
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "chunked inválido")
}

/// Lê uma linha terminada em CRLF estrito, com limite de tamanho.
async fn read_crlf_line<R: AsyncBufRead + Unpin>(r: &mut R, limit: u64) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    AsyncReadExt::take(&mut *r, limit)
        .read_until(b'\n', &mut line)
        .await?;
    let ok = line.ends_with(b"\r\n")
        && line[..line.len() - 2]
            .iter()
            .all(|&b| b != b'\r' && b != b'\n' && b != 0);
    if ok { Ok(line) } else { Err(invalid()) }
}

/// Repassa um corpo chunked sem alterar, parando no fim real (após os trailers).
async fn forward_chunked<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin>(
    r: &mut R,
    w: &mut W,
) -> io::Result<()> {
    loop {
        let line = read_crlf_line(r, 4096).await?;
        let hex = line[..line.len() - 2]
            .split(|&b| b == b';')
            .next()
            .unwrap_or(&[]);
        if hex.is_empty() || hex.len() > 12 || !hex.iter().all(u8::is_ascii_hexdigit) {
            return Err(invalid());
        }
        let size = u64::from_str_radix(std::str::from_utf8(hex).map_err(|_| invalid())?, 16)
            .map_err(|_| invalid())?;
        w.write_all(&line).await?;
        if size == 0 {
            loop {
                let t = read_crlf_line(r, 8192).await?;
                w.write_all(&t).await?;
                if t == b"\r\n" {
                    return Ok(());
                }
            }
        }
        let c = tokio::io::copy(&mut AsyncReadExt::take(&mut *r, size), w).await?;
        if c != size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut crlf = [0u8; 2];
        r.read_exact(&mut crlf).await?;
        if &crlf != b"\r\n" {
            return Err(invalid());
        }
        w.write_all(&crlf).await?;
    }
}

#[cfg(test)]
mod credential_tests {
    use super::ct_eq;

    #[test]
    fn comparacao_exige_tamanho_exato() {
        let expected = b"octryx:teste";
        assert!(ct_eq(expected, expected));
        assert!(!ct_eq(b"octryx:outro", expected));
        let mut longer = expected.to_vec();
        longer.extend_from_slice(&[0; 256]);
        assert!(!ct_eq(&longer, expected));
    }
}

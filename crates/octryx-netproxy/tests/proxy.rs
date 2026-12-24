//! Testes do proxy com resolvedor e conector falsos (sem rede externa).

use octryx_netproxy::{BoxFut, Connector, DeniedFn, DomainRules, NetProxy, ProxyConfig, Resolver};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PUBLICO: &str = "93.184.216.34";

struct FakeResolver {
    map: Mutex<HashMap<String, Vec<IpAddr>>>,
    calls: AtomicUsize,
}

impl FakeResolver {
    fn new(entries: &[(&str, &[&str])]) -> Arc<Self> {
        let map = entries
            .iter()
            .map(|(h, ips)| {
                (
                    h.to_string(),
                    ips.iter().map(|i| i.parse().unwrap()).collect(),
                )
            })
            .collect();
        Arc::new(Self {
            map: Mutex::new(map),
            calls: AtomicUsize::new(0),
        })
    }
}

impl Resolver for FakeResolver {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> BoxFut<'a, io::Result<Vec<IpAddr>>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let r = self.map.lock().unwrap().get(host).cloned();
        Box::pin(async move { r.ok_or_else(|| io::Error::other("sem registro")) })
    }
}

/// Conector de teste: ignora o endereço pedido e liga no servidor local. A checagem de
/// faixa já aconteceu antes dele; os endereços recebidos ficam em `seen`.
struct Redirect {
    to: SocketAddr,
    seen: Mutex<Vec<SocketAddr>>,
}

impl Redirect {
    fn new(to: SocketAddr) -> Arc<Self> {
        Arc::new(Self {
            to,
            seen: Mutex::new(vec![]),
        })
    }
    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl Connector for Redirect {
    fn connect(&self, addr: SocketAddr) -> BoxFut<'_, io::Result<TcpStream>> {
        self.seen.lock().unwrap().push(addr);
        Box::pin(TcpStream::connect(self.to))
    }
}

struct Hang;

impl Connector for Hang {
    fn connect(&self, _addr: SocketAddr) -> BoxFut<'_, io::Result<TcpStream>> {
        Box::pin(std::future::pending())
    }
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn auth_line(cred: &str) -> String {
    format!(
        "Proxy-Authorization: Basic {}\r\n",
        b64(format!("octryx:{cred}").as_bytes())
    )
}

/// Servidor que devolve tudo o que recebe (até EOF) e depois fecha o seu lado.
async fn echo_server() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
                let _ = w.shutdown().await;
            });
        }
    });
    addr
}

/// Origem HTTP: lê o pedido completo (cabeçalho + corpo até `fim`), guarda os bytes e responde.
async fn origin_server(fim: &'static [u8]) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let got = Arc::new(Mutex::new(Vec::new()));
    let g = got.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let g = g.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while !buf.ends_with(fim) {
                    match s.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    }
                }
                *g.lock().unwrap() = buf;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
                let _ = s.shutdown().await;
            });
        }
    });
    (addr, got)
}

struct Rig {
    proxy: NetProxy,
    resolver: Arc<FakeResolver>,
    conn: Arc<Redirect>,
    denied: Arc<Mutex<Vec<(String, String, u16)>>>,
}

async fn rig_with(cfg: ProxyConfig, to: SocketAddr, hosts: &[&str]) -> Rig {
    let entries: Vec<(&str, &[&str])> = hosts.iter().map(|h| (*h, &[PUBLICO][..])).collect();
    let resolver = FakeResolver::new(&entries);
    let conn = Redirect::new(to);
    let denied = Arc::new(Mutex::new(Vec::new()));
    let d = denied.clone();
    let cb: DeniedFn = Arc::new(move |s, h, p| d.lock().unwrap().push((s.into(), h.into(), p)));
    let proxy = NetProxy::start_with(cfg, resolver.clone(), conn.clone(), cb)
        .await
        .unwrap();
    Rig {
        proxy,
        resolver,
        conn,
        denied,
    }
}

async fn rig(to: SocketAddr, hosts: &[&str]) -> Rig {
    rig_with(ProxyConfig::default(), to, hosts).await
}

fn rules(r: &[&str]) -> DomainRules {
    DomainRules::new(r).unwrap()
}

/// Envia bytes e lê a resposta até o proxy fechar.
async fn raw(port: u16, data: &[u8]) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(data).await.unwrap();
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    String::from_utf8_lossy(&out).into_owned()
}

fn status(resp: &str) -> u16 {
    resp.split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

fn connect_req(host: &str, cred: &str) -> String {
    format!(
        "CONNECT {host} HTTP/1.1\r\nHost: {host}\r\n{}\r\n",
        auth_line(cred)
    )
}

async fn open_tunnel(port: u16, host: &str, cred: &str) -> TcpStream {
    let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(connect_req(host, cred).as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8; 1];
        assert_eq!(s.read(&mut b).await.unwrap(), 1, "proxy fechou: {head:?}");
        head.push(b[0]);
    }
    assert_eq!(status(&String::from_utf8_lossy(&head)), 200);
    s
}

#[tokio::test]
async fn sem_credencial_ou_errada_ou_removida_da_407() {
    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let port = r.proxy.port();

    let sem = raw(
        port,
        b"CONNECT exemplo.com:443 HTTP/1.1\r\nHost: exemplo.com:443\r\n\r\n",
    )
    .await;
    let errada = raw(port, connect_req("exemplo.com:443", "errada").as_bytes()).await;
    let usuario = format!(
        "CONNECT exemplo.com:443 HTTP/1.1\r\nHost: exemplo.com:443\r\nProxy-Authorization: Basic {}\r\n\r\n",
        b64(format!("outro:{}", cred.as_str()).as_bytes())
    );
    let usuario = raw(port, usuario.as_bytes()).await;
    for resp in [&sem, &errada, &usuario] {
        assert_eq!(status(resp), 407, "{resp}");
        assert!(resp.contains("Proxy-Authenticate"));
    }
    // A mensagem é a mesma nos três casos: não revela o motivo.
    let corpo = |s: &str| s.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    assert_eq!(corpo(&sem), corpo(&errada));
    assert_eq!(corpo(&sem), corpo(&usuario));

    let ok = open_tunnel(port, "exemplo.com:443", cred.as_str()).await;
    drop(ok);
    r.proxy.unregister("s1");
    let removida = raw(
        port,
        connect_req("exemplo.com:443", cred.as_str()).as_bytes(),
    )
    .await;
    assert_eq!(status(&removida), 407);
}

// A simulação não executa clientes instalados nem usa o chaveiro do sistema.
#[tokio::test]
async fn connect_entrega_prefixo_tls_sem_repassar_credenciais_do_proxy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let r = rig(listener.local_addr().unwrap(), &["probe.invalid"]).await;
    let cred = r.proxy.register("tls", rules(&["probe.invalid:443"]));
    let prefixo = [0x16, 0x03, 0x01, 0x00, 0x40, 0x01];
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut cliente = open_tunnel(r.proxy.port(), "probe.invalid:443", cred.as_str()).await;
        let (mut destino, _) = listener.accept().await.unwrap();
        cliente.write_all(&prefixo).await.unwrap();
        cliente.shutdown().await.unwrap();
        let mut recebido = Vec::new();
        destino.read_to_end(&mut recebido).await.unwrap();
        assert!(
            recebido == prefixo,
            "o destino deve receber apenas os bytes do túnel"
        );
    })
    .await
    .expect("tempo esgotado no túnel local");
}

#[tokio::test]
async fn connect_liberado_troca_1mib_nos_dois_sentidos() {
    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let s = open_tunnel(r.proxy.port(), "exemplo.com:443", cred.as_str()).await;
    let (mut rd, mut wr) = s.into_split();
    let dados: Vec<u8> = (0..(1024 * 1024)).map(|i| (i % 251) as u8).collect();
    let esperado = dados.clone();
    let w = tokio::spawn(async move {
        wr.write_all(&dados).await.unwrap();
        // Meio fechamento: o eco ainda deve devolver tudo e fechar depois.
        wr.shutdown().await.unwrap();
    });
    let mut recebido = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), rd.read_to_end(&mut recebido))
        .await
        .unwrap()
        .unwrap();
    w.await.unwrap();
    assert_eq!(recebido.len(), esperado.len());
    assert!(recebido == esperado);
    assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        r.conn.seen.lock().unwrap()[0],
        format!("{PUBLICO}:443").parse().unwrap()
    );
}

#[tokio::test]
async fn negado_gera_403_e_um_so_aviso() {
    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    for _ in 0..3 {
        let resp = raw(
            r.proxy.port(),
            connect_req("outro.com:443", cred.as_str()).as_bytes(),
        )
        .await;
        assert_eq!(status(&resp), 403, "{resp}");
        assert!(
            resp.contains("outro.com") && resp.contains("humano"),
            "{resp}"
        );
    }
    let resp = raw(
        r.proxy.port(),
        connect_req("terceiro.com:443", cred.as_str()).as_bytes(),
    )
    .await;
    assert_eq!(status(&resp), 403);
    let d = r.denied.lock().unwrap().clone();
    assert_eq!(
        d,
        vec![
            ("s1".into(), "outro.com".into(), 443),
            ("s1".into(), "terceiro.com".into(), 443)
        ]
    );
    assert_eq!(r.conn.count(), 0);
    assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn faixas_proibidas_recusadas_mesmo_com_dominio_liberado() {
    let echo = echo_server().await;
    let ips = [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.9",
        "192.168.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "224.0.0.1",
        "0.0.0.0",
        "240.0.0.1",
        "255.255.255.255",
        "::1",
        "::",
        "fc00::1",
        "fd00::5",
        "fe80::1",
        "ff02::1",
        "::ffff:8.8.8.8",
        "::ffff:127.0.0.1",
        "2002:0808:0808::1",
        "64:ff9b::808:808",
        "64:ff9b::7f00:1",
    ];
    let entries: Vec<(String, Vec<&str>)> = ips
        .iter()
        .enumerate()
        .map(|(i, ip)| (format!("h{i}.exemplo.com"), vec![*ip]))
        .collect();
    let refs: Vec<(&str, &[&str])> = entries
        .iter()
        .map(|(h, v)| (h.as_str(), v.as_slice()))
        .collect();
    let resolver = FakeResolver::new(&refs);
    let conn = Redirect::new(echo);
    let cb: DeniedFn = Arc::new(|_, _, _| {});
    let proxy = NetProxy::start_with(ProxyConfig::default(), resolver, conn.clone(), cb)
        .await
        .unwrap();
    let cred = proxy.register("s1", rules(&["*.exemplo.com"]));
    for (i, ip) in ips.iter().enumerate() {
        let resp = raw(
            proxy.port(),
            connect_req(&format!("h{i}.exemplo.com:443"), cred.as_str()).as_bytes(),
        )
        .await;
        assert_eq!(status(&resp), 403, "{ip}: {resp}");
    }
    assert_eq!(conn.count(), 0);
}

#[tokio::test]
async fn ip_literal_so_se_estiver_nas_regras_e_nunca_em_faixa_proibida() {
    let echo = echo_server().await;
    let r = rig(echo, &[]).await;
    let cred = r.proxy.register(
        "s1",
        rules(&[
            "93.184.216.34",
            "127.0.0.1",
            "10.0.0.1",
            "[::1]",
            "[::ffff:8.8.8.8]",
            "169.254.169.254",
        ]),
    );
    let port = r.proxy.port();
    // Fora das regras.
    let resp = raw(port, connect_req("8.8.8.8:443", cred.as_str()).as_bytes()).await;
    assert_eq!(status(&resp), 403);
    // Nas regras, mas em faixa proibida.
    for h in [
        "127.0.0.1:443",
        "10.0.0.1:443",
        "[::1]:443",
        "[::ffff:8.8.8.8]:443",
        "169.254.169.254:80",
    ] {
        let resp = raw(port, connect_req(h, cred.as_str()).as_bytes()).await;
        assert_eq!(status(&resp), 403, "{h}: {resp}");
    }
    assert_eq!(r.conn.count(), 0);
    // Nas regras e pública: passa, sem consultar o resolvedor.
    let t = open_tunnel(port, "93.184.216.34:443", cred.as_str()).await;
    drop(t);
    assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn nome_com_ip_publico_e_privado_recusa_a_conexao_inteira() {
    let echo = echo_server().await;
    let resolver = FakeResolver::new(&[
        ("misto.exemplo.com", &[PUBLICO, "10.0.0.7"]),
        ("misto2.exemplo.com", &["10.0.0.7", PUBLICO]),
    ]);
    let conn = Redirect::new(echo);
    let cb: DeniedFn = Arc::new(|_, _, _| {});
    let proxy = NetProxy::start_with(ProxyConfig::default(), resolver.clone(), conn.clone(), cb)
        .await
        .unwrap();
    let cred = proxy.register("s1", rules(&["*.exemplo.com"]));
    for h in ["misto.exemplo.com:443", "misto2.exemplo.com:443"] {
        let resp = raw(proxy.port(), connect_req(h, cred.as_str()).as_bytes()).await;
        assert_eq!(status(&resp), 403, "{resp}");
    }
    assert_eq!(conn.count(), 0);
}

#[tokio::test]
async fn resolvedor_chamado_uma_vez_e_conecta_no_endereco_validado() {
    let echo = echo_server().await;
    let resolver = FakeResolver::new(&[("multi.exemplo.com", &[PUBLICO, "8.8.8.8"])]);
    let conn = Redirect::new(echo);
    let cb: DeniedFn = Arc::new(|_, _, _| {});
    let proxy = NetProxy::start_with(ProxyConfig::default(), resolver.clone(), conn.clone(), cb)
        .await
        .unwrap();
    let cred = proxy.register("s1", rules(&["multi.exemplo.com"]));
    let t = open_tunnel(proxy.port(), "multi.exemplo.com:443", cred.as_str()).await;
    drop(t);
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    // Troca o DNS depois: a conexão em curso não consulta de novo.
    resolver.map.lock().unwrap().insert(
        "multi.exemplo.com".into(),
        vec!["127.0.0.1".parse().unwrap()],
    );
    assert_eq!(resolver.calls.load(Ordering::SeqCst), 1);
    let seen = conn.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![format!("{PUBLICO}:443").parse::<SocketAddr>().unwrap()]
    );
}

#[tokio::test]
async fn http_absoluto_com_content_length() {
    let (origin, got) = origin_server(b"corpo-cl").await;
    let r = rig(origin, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let req = format!(
        "POST http://exemplo.com/caminho?q=1 HTTP/1.1\r\nHost: exemplo.com\r\n{}Proxy-Connection: keep-alive\r\nKeep-Alive: 5\r\nConnection: keep-alive, X-Segredo\r\nX-Segredo: 1\r\nX-Fica: sim\r\nContent-Length: 8\r\n\r\ncorpo-cl",
        auth_line(cred.as_str())
    );
    let resp = raw(r.proxy.port(), req.as_bytes()).await;
    assert_eq!(status(&resp), 200, "{resp}");
    assert!(resp.ends_with("ok"));
    let enviado = String::from_utf8(got.lock().unwrap().clone()).unwrap();
    assert!(
        enviado.starts_with("POST /caminho?q=1 HTTP/1.1\r\nHost: exemplo.com\r\n"),
        "{enviado}"
    );
    assert!(enviado.contains("X-Fica: sim\r\n"));
    assert!(enviado.contains("Connection: close\r\n"));
    assert!(enviado.contains("Content-Length: 8\r\n"));
    assert!(enviado.ends_with("\r\n\r\ncorpo-cl"));
    let low = enviado.to_ascii_lowercase();
    for proibido in [
        "proxy-authorization",
        "proxy-connection",
        "keep-alive",
        "x-segredo",
        "keep-alive",
    ] {
        assert!(!low.contains(proibido), "{proibido} vazou: {enviado}");
    }
    assert!(!enviado.contains(cred.as_str()));
}

#[tokio::test]
async fn http_absoluto_com_chunked() {
    let (origin, got) = origin_server(b"0\r\n\r\n").await;
    let r = rig(origin, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let corpo = "5\r\nabcde\r\n3;ext=1\r\nxyz\r\n0\r\n\r\n";
    let req = format!(
        "POST http://exemplo.com HTTP/1.1\r\nHost: exemplo.com\r\n{}Transfer-Encoding: chunked\r\n\r\n{corpo}",
        auth_line(cred.as_str())
    );
    let resp = raw(r.proxy.port(), req.as_bytes()).await;
    assert_eq!(status(&resp), 200, "{resp}");
    let enviado = String::from_utf8(got.lock().unwrap().clone()).unwrap();
    assert!(enviado.starts_with("POST / HTTP/1.1\r\n"), "{enviado}");
    assert!(enviado.contains("Transfer-Encoding: chunked\r\n"));
    assert!(enviado.ends_with(&format!("\r\n\r\n{corpo}")));
}

#[tokio::test]
async fn requisicoes_ambiguas_dao_400_sem_conectar() {
    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let a = auth_line(cred.as_str());
    let casos: Vec<(&str, String)> = vec![
        (
            "CL repetido",
            format!(
                "POST http://exemplo.com/ HTTP/1.1\r\n{a}Content-Length: 1\r\nContent-Length: 1\r\n\r\nx"
            ),
        ),
        (
            "CL com TE",
            format!(
                "POST http://exemplo.com/ HTTP/1.1\r\n{a}Content-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\nx"
            ),
        ),
        (
            "linha dobrada",
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{a}X-A: 1\r\n  dobrada\r\n\r\n"),
        ),
        (
            "CR solto",
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{a}X-A: 1\rX-B: 2\r\n\r\n"),
        ),
        (
            "LF solto",
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{a}X-A: 1\nX-B: 2\r\n\r\n"),
        ),
        (
            "NUL",
            format!("GET http://exemplo.com/ HTTP/1.1\r\n{a}X-A: 1\0\r\n\r\n"),
        ),
        (
            "userinfo",
            format!("GET http://user:senha\x40exemplo.com/ HTTP/1.1\r\n{a}\r\n"),
        ),
        (
            "userinfo em CONNECT",
            format!("CONNECT user\x40exemplo.com:443 HTTP/1.1\r\n{a}\r\n"),
        ),
        (
            "Host divergente",
            format!("GET http://exemplo.com/ HTTP/1.1\r\nHost: evil.com\r\n{a}\r\n"),
        ),
        (
            "Host repetido",
            format!(
                "GET http://exemplo.com/ HTTP/1.1\r\nHost: exemplo.com\r\nHost: exemplo.com\r\n{a}\r\n"
            ),
        ),
        (
            "forma de origem",
            format!("GET / HTTP/1.1\r\nHost: exemplo.com\r\n{a}\r\n"),
        ),
        (
            "https absoluto",
            format!("GET https://exemplo.com/ HTTP/1.1\r\n{a}\r\n"),
        ),
    ];
    for (nome, req) in casos {
        let resp = raw(r.proxy.port(), req.as_bytes()).await;
        assert_eq!(status(&resp), 400, "{nome}: {resp}");
    }
    assert_eq!(r.conn.count(), 0);
}

#[tokio::test]
async fn cabecalho_grande_431_e_lento_408() {
    let echo = echo_server().await;
    let cfg = ProxyConfig::for_test(Duration::from_millis(400), Duration::from_secs(5), 256);
    let r = rig_with(cfg, echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let grande = format!(
        "GET http://exemplo.com/ HTTP/1.1\r\n{}X-Grande: {}\r\n\r\n",
        auth_line(cred.as_str()),
        "a".repeat(17 * 1024)
    );
    assert_eq!(status(&raw(r.proxy.port(), grande.as_bytes()).await), 431);
    // Sem nunca terminar: estoura o limite antes do fim do cabeçalho.
    let sem_fim = format!(
        "GET http://exemplo.com/ HTTP/1.1\r\nX: {}",
        "a".repeat(20 * 1024)
    );
    assert_eq!(status(&raw(r.proxy.port(), sem_fim.as_bytes()).await), 431);

    // Lento: um byte por vez, sem terminar dentro do prazo.
    let mut s = TcpStream::connect(("127.0.0.1", r.proxy.port()))
        .await
        .unwrap();
    for b in b"GET http://exemplo.com/ HTT" {
        if s.write_all(&[*b]).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    let mut out = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
    assert_eq!(status(&String::from_utf8_lossy(&out)), 408);
}

#[tokio::test]
async fn conectar_demorado_da_504_e_excesso_de_conexoes_503() {
    let echo = echo_server().await;
    let resolver = FakeResolver::new(&[("lento.exemplo.com", &[PUBLICO])]);
    let cb: DeniedFn = Arc::new(|_, _, _| {});
    let cfg = ProxyConfig::for_test(Duration::from_secs(5), Duration::from_millis(300), 256);
    let proxy = NetProxy::start_with(cfg, resolver, Arc::new(Hang), cb)
        .await
        .unwrap();
    let cred = proxy.register("s1", rules(&["lento.exemplo.com"]));
    let resp = raw(
        proxy.port(),
        connect_req("lento.exemplo.com:443", cred.as_str()).as_bytes(),
    )
    .await;
    assert_eq!(status(&resp), 504, "{resp}");

    let r = rig_with(
        ProxyConfig::for_test(Duration::from_secs(5), Duration::from_secs(5), 1),
        echo,
        &["exemplo.com"],
    )
    .await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let outra = r.proxy.register("s2", rules(&["exemplo.com"]));
    let t = open_tunnel(r.proxy.port(), "exemplo.com:443", cred.as_str()).await;
    let resp = raw(
        r.proxy.port(),
        connect_req("exemplo.com:443", cred.as_str()).as_bytes(),
    )
    .await;
    assert_eq!(status(&resp), 503, "{resp}");
    // O limite é por sessão.
    let t2 = open_tunnel(r.proxy.port(), "exemplo.com:443", outra.as_str()).await;
    drop((t, t2));
}

#[tokio::test]
async fn unregister_derruba_tunel_aberto() {
    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let outra = r.proxy.register("s2", rules(&["exemplo.com"]));
    let mut a = open_tunnel(r.proxy.port(), "exemplo.com:443", cred.as_str()).await;
    let mut b = open_tunnel(r.proxy.port(), "exemplo.com:443", outra.as_str()).await;
    a.write_all(b"oi").await.unwrap();
    let mut buf = [0u8; 2];
    a.read_exact(&mut buf).await.unwrap();
    r.proxy.unregister("s1");
    let mut resto = Vec::new();
    let fim = tokio::time::timeout(Duration::from_secs(5), a.read_to_end(&mut resto)).await;
    assert!(fim.is_ok(), "túnel não caiu");
    // A outra sessão segue viva.
    b.write_all(b"ok").await.unwrap();
    b.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ok");
}

#[tokio::test]
async fn shutdown_encerra_tuneis_e_listener() {
    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let mut t = open_tunnel(r.proxy.port(), "exemplo.com:443", cred.as_str()).await;
    let port = r.proxy.port();
    r.proxy.shutdown();
    let mut resto = Vec::new();
    let fim = tokio::time::timeout(Duration::from_secs(5), t.read_to_end(&mut resto)).await;
    assert!(fim.is_ok(), "túnel não caiu");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
async fn sessao_a_nao_usa_regra_da_b_e_update_vale_para_novas() {
    let echo = echo_server().await;
    let r = rig(echo, &["a.com", "b.com"]).await;
    let ca = r.proxy.register("A", rules(&["a.com"]));
    let cb = r.proxy.register("B", rules(&["b.com"]));
    let port = r.proxy.port();
    assert_eq!(
        status(&raw(port, connect_req("b.com:443", ca.as_str()).as_bytes()).await),
        403
    );
    assert_eq!(
        status(&raw(port, connect_req("a.com:443", cb.as_str()).as_bytes()).await),
        403
    );
    drop(open_tunnel(port, "a.com:443", ca.as_str()).await);
    drop(open_tunnel(port, "b.com:443", cb.as_str()).await);
    {
        let d = r.denied.lock().unwrap();
        assert!(d.contains(&("A".into(), "b.com".into(), 443)));
        assert!(d.contains(&("B".into(), "a.com".into(), 443)));
    }
    assert!(r.proxy.update_rules("A", rules(&["a.com", "b.com"])));
    drop(open_tunnel(port, "b.com:443", ca.as_str()).await);
    assert!(!r.proxy.update_rules("nao-existe", rules(&["a.com"])));
}

#[derive(Clone)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl io::Write for Buf {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn credencial_fora_do_debug_e_dos_logs() {
    let logs = Buf(Arc::new(Mutex::new(Vec::new())));
    let l2 = logs.clone();
    let sub = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || l2.clone())
        .finish();
    let _g = tracing::subscriber::set_default(sub);

    let echo = echo_server().await;
    let r = rig(echo, &["exemplo.com"]).await;
    let cred = r.proxy.register("s1", rules(&["exemplo.com"]));
    let port = r.proxy.port();
    let s = cred.as_str().to_string();
    let b = b64(format!("octryx:{s}").as_bytes());

    drop(open_tunnel(port, "exemplo.com:443", &s).await);
    let _ = raw(port, connect_req("exemplo.com:443", "errada").as_bytes()).await;
    let _ = raw(port, connect_req("outro.com:443", &s).as_bytes()).await;
    let _ = raw(
        port,
        format!(
            "GET http://exemplo.com/ HTTP/1.1\r\n{}X\r\n\r\n",
            auth_line(&s)
        )
        .as_bytes(),
    )
    .await;
    r.proxy.update_rules("s1", rules(&["exemplo.com"]));
    r.proxy.unregister("s1");

    let dbg = format!("{cred:?} {:?}", r.proxy);
    assert!(!dbg.contains(&s));
    let saida = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert!(!saida.is_empty(), "esperava algum log");
    assert!(!saida.contains(&s) && !saida.contains(&b), "{saida}");
}

/// Não responde no primeiro endereço e redireciona os demais.
struct PrimeiroTrava {
    trava: IpAddr,
    to: SocketAddr,
}

impl Connector for PrimeiroTrava {
    fn connect(&self, addr: SocketAddr) -> BoxFut<'_, std::io::Result<TcpStream>> {
        Box::pin(async move {
            if addr.ip() == self.trava {
                std::future::pending::<()>().await;
            }
            TcpStream::connect(self.to).await
        })
    }
}

#[tokio::test]
async fn endereco_que_nao_responde_nao_impede_o_seguinte() {
    let echo = echo_server().await;
    let resolver = FakeResolver::new(&[("dois.exemplo.com", &["2606:4700::1111", PUBLICO])]);
    let cb: DeniedFn = Arc::new(|_, _, _| {});
    let cfg = ProxyConfig::for_test(Duration::from_secs(5), Duration::from_millis(600), 256);
    let conector = PrimeiroTrava {
        trava: "2606:4700::1111".parse().unwrap(),
        to: echo,
    };
    let proxy = NetProxy::start_with(cfg, resolver, Arc::new(conector), cb)
        .await
        .unwrap();
    let cred = proxy.register("s1", rules(&["dois.exemplo.com"]));
    let _tunel = open_tunnel(proxy.port(), "dois.exemplo.com:443", cred.as_str()).await;
}

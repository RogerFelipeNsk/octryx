//! Proxy de rede local (127.0.0.1) com lista de domínios por sessão.
//!
//! Um único proxy atende várias sessões. Cada sessão recebe uma credencial aleatória
//! (`Proxy-Authorization: Basic octryx:<credencial>`) e uma lista de domínios. Aceita
//! `CONNECT host:porta` e `http://` em forma absoluta. O nome é resolvido uma vez no
//! proxy e a conexão vai só para endereços já validados.

mod http;
mod ip;
mod proxy;
mod rules;

pub use proxy::{
    BoxFut, Connector, Credential, DeniedFn, NetProxy, ProxyConfig, Resolver, SystemResolver,
    TcpConnector,
};
pub use rules::{DomainRules, RuleError};

//! Protocolo de adaptadores locais. Somente o conector conhece a API do provedor.
use super::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::UnixStream,
    },
    path::PathBuf,
};
pub(super) struct Page {
    pub cards: Vec<Card>,
    pub cursor: Option<String>,
}
pub(super) trait Api {
    fn connect(&mut self, map: Mapping) -> Result<Connection>;
    fn page(
        &mut self,
        conn: &Connection,
        cursor: Option<&str>,
        existing: &BTreeMap<String, Card>,
    ) -> Result<Page>;
    fn item(&mut self, conn: &Connection, id: &str) -> Result<Card>;
    fn publish(&mut self, conn: &Connection, intent: &Intent) -> Result<()>;
}

pub(super) enum Provider<'a> {
    Monday(monday::Remote<'a>),
    Socket(Bridge),
}
pub(super) struct Bridge {
    path: PathBuf,
    calls: u64,
    bytes: u64,
    wait: i64,
}
impl<'a> Provider<'a> {
    pub fn new(name: &str, root: &'a Path, data: &Path) -> Self {
        if name == "monday" {
            Self::Monday(monday::Remote {
                root: Some(root),
                ..Default::default()
            })
        } else {
            Self::Socket(Bridge {
                path: data.join("connectors").join(format!("{name}.sock")),
                calls: 0,
                bytes: 0,
                wait: 0,
            })
        }
    }
    pub fn metrics(&self) -> (u64, u64, i64) {
        match self {
            Self::Monday(m) => (m.calls, m.bytes, m.wait),
            Self::Socket(b) => (b.calls, b.bytes, b.wait),
        }
    }
}
impl Bridge {
    fn call(&mut self, body: Value) -> Result<Value> {
        let dir = self.path.parent().unwrap();
        let meta = dir
            .symlink_metadata()
            .context("instale o conector no diretório connectors da base local")?;
        let socket = self
            .path
            .symlink_metadata()
            .context("conector local indisponível")?;
        let owner = std::fs::metadata(std::env::home_dir().context("HOME ausente")?)?.uid();
        ensure!(
            meta.is_dir()
                && meta.uid() == owner
                && meta.permissions().mode() & 0o077 == 0
                && socket.file_type().is_socket()
                && socket.uid() == owner,
            "diretório do conector deve ser privado e pertencer ao operador"
        );
        let mut stream = UnixStream::connect(&self.path)?;
        let limit = Some(std::time::Duration::from_secs(15));
        stream.set_read_timeout(limit)?;
        stream.set_write_timeout(limit)?;
        let request = serde_json::to_vec(&json!({"protocol":1,"request":body}))?;
        self.calls += 1;
        self.bytes += request.len() as u64;
        stream.write_all(&request)?;
        stream.write_all(b"\n")?;
        let mut buf = Vec::new();
        BufReader::new(stream.take(8 * 1024 * 1024)).read_until(b'\n', &mut buf)?;
        self.bytes += buf.len() as u64;
        ensure!(
            buf.last() == Some(&b'\n'),
            "resposta incompleta do conector"
        );
        let v: Value = serde_json::from_slice(&buf)?;
        self.wait = v["retry_after"].as_i64().unwrap_or_default().max(0);
        ensure!(
            v["protocol"] == 1 && v["ok"] == true,
            "conector recusou a operação. Verifique acesso, revisão e limites"
        );
        if let Some(c) = body.get("connection") {
            ensure!(
                v["account"] == c["account"]
                    && v["user"] == c["user"]
                    && v["board"] == c["map"]["board"]
                    && v["group"] == c["map"]["group"],
                "resposta de outra origem"
            );
        }
        Ok(v)
    }
}
fn required(v: &Value, key: &str) -> Result<String> {
    Ok(v[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .context("campo obrigatório ausente no conector")?
        .to_owned())
}
fn normalize(v: &Value) -> Result<Card> {
    let fields: Fields = serde_json::from_value(v["fields"].clone())?;
    fields.validate_size()?;
    // O escopo e a verificação são decisões do operador local.
    let fields = Fields {
        scope: String::new(),
        validation: String::new(),
        ..fields
    };
    let revision = required(v, "revision")?;
    Ok(Card {
        id: required(v, "id")?,
        updated: revision.clone(),
        revision,
        fields,
        status: v["status"].as_str().unwrap_or_default().into(),
    })
}
impl Api for Provider<'_> {
    fn connect(&mut self, map: Mapping) -> Result<Connection> {
        match self {
            Self::Monday(m) => m.connect(map),
            Self::Socket(b) => {
                let v = b.call(json!({"op":"connect","map":map}))?;
                ensure!(
                    v["board"] == map.board && v["group"] == map.group,
                    "destino incompatível"
                );
                Ok(Connection {
                    account: required(&v, "account")?,
                    user: required(&v, "user")?,
                    name: required(&v, "name")?,
                    map,
                    write: false,
                    can_publish: v["can_publish"] == true,
                    missing: serde_json::from_value(v["missing"].clone())?,
                })
            }
        }
    }
    fn page(
        &mut self,
        conn: &Connection,
        cursor: Option<&str>,
        existing: &BTreeMap<String, Card>,
    ) -> Result<Page> {
        match self {
            Self::Monday(m) => m.page(conn, cursor, existing),
            Self::Socket(b) => {
                let v =
                    b.call(json!({"op":"page","connection":conn,"cursor":cursor,"limit":50}))?;
                let rows = v["items"].as_array().context("página inválida")?;
                ensure!(rows.len() <= 50, "página muito grande");
                Ok(Page {
                    cards: rows.iter().map(normalize).collect::<Result<_>>()?,
                    cursor: serde_json::from_value(
                        v.get("cursor").context("cursor ausente")?.clone(),
                    )?,
                })
            }
        }
    }
    fn item(&mut self, conn: &Connection, id: &str) -> Result<Card> {
        match self {
            Self::Monday(m) => m.item(conn, id),
            Self::Socket(b) => {
                let v = b.call(json!({"op":"item","connection":conn,"id":id}))?;
                let c = normalize(&v["item"])?;
                ensure!(c.id == id, "item divergente");
                Ok(c)
            }
        }
    }
    fn publish(&mut self, conn: &Connection, intent: &Intent) -> Result<()> {
        match self {
            Self::Monday(m) => m.publish(conn, intent),
            Self::Socket(b) => {
                let v=b.call(json!({"op":"publish","connection":conn,"id":intent.id,"expected_revision":intent.revision,"status":intent.to,"idempotency_key":intent.confirmation}))?;
                ensure!(v["id"] == intent.id, "confirmação divergente");
                Ok(())
            }
        }
    }
}

use super::*;
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Remote<'a> {
    pub root: Option<&'a Path>,
    pub calls: u64,
    pub bytes: u64,
    pub wait: i64,
}
fn text(v: &Value) -> Result<String> {
    Ok(v.as_str()
        .context("resposta incompleta do monday")?
        .to_owned())
}
fn array(v: &Value) -> Result<&Vec<Value>> {
    v.as_array().context("lista indisponível no monday")
}
fn identity(result: &Value, c: &Connection) -> Result<()> {
    ensure!(
        result["me"]["account"]["id"] == c.account && result["me"]["id"] == c.user,
        "identidade do monday alterada"
    );
    Ok(())
}
fn card(v: &Value, map: &Mapping) -> Result<Card> {
    let id = text(&v["id"])?;
    ensure!(
        v["board"]["id"] == map.board && v["group"]["id"] == map.group,
        "item movido ou fora do escopo"
    );
    let values = array(&v["column_values"])?;
    let col = |name: &str| {
        values
            .iter()
            .find(|c| c["id"] == name)
            .and_then(|c| c["text"].as_str())
            .unwrap_or("")
            .to_owned()
    };
    let mut objective = col(&map.description);
    let mut acceptance = col(&map.acceptance);
    if map.acceptance.is_empty() || map.acceptance == map.description {
        acceptance = String::new();
        for marker in ["\nAceite\n", "\nCritérios de aceite\n", "\nAceite:"] {
            if let Some((before, after)) = objective.split_once(marker) {
                acceptance = after.split("\n\n").next().unwrap_or("").trim().into();
                objective = before.trim().into();
                break;
            }
        }
    }
    let fields = Fields {
        title: text(&v["name"])?,
        objective,
        acceptance,
        owner: col(&map.owner),
        ..Fields::default()
    };
    fields.validate_size()?;
    let updated = text(&v["updated_at"])?;
    let status = col(&map.status);
    let revision = digest(&(&id, &updated, &fields, &status, values));
    Ok(Card {
        id,
        updated,
        fields,
        status,
        revision,
    })
}

impl Remote<'_> {
    fn request(&mut self, query: &str, variables: Value) -> Result<Value> {
        let token = crate::credentials::monday(self.root.context("projeto ausente")?)?;
        let agent = ureq::Agent::config_builder()
            .max_redirects(0)
            .proxy(None)
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(18)))
            .build()
            .new_agent();
        let body = serde_json::to_vec(&json!({"query":query,"variables":variables}))?;
        self.calls += 1;
        self.bytes += body.len() as u64;
        let mut response = agent
            .post("https://api.monday.com/v2")
            .header("Authorization", token.as_str())
            .header("API-Version", "2026-10")
            .header("Content-Type", "application/json")
            .send(body.as_slice())
            .map_err(|_| anyhow::anyhow!("falha de comunicação com o monday"))?;
        self.wait = response
            .headers()
            .get("retry-after")
            .and_then(|s| s.to_str().ok()?.parse::<i64>().ok())
            .unwrap_or(0)
            .max(0);
        ensure!(
            response.status().is_success(),
            "monday respondeu HTTP {}",
            response.status().as_u16()
        );
        let bytes = response
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| anyhow::anyhow!("resposta do monday indisponível"))?;
        self.bytes += bytes.len() as u64;
        let resp: Value = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("resposta inválida do monday"))?;
        if let Some(err) = resp["errors"].as_array().and_then(|a| a.first()) {
            self.wait = self
                .wait
                .max(err["extensions"]["retry_in_seconds"].as_i64().unwrap_or(0));
            bail!("operação recusada pelo monday. Confira acesso, mapeamento e limites");
        }
        ensure!(resp["data"].is_object(), "resposta sem dados");
        Ok(resp["data"].clone())
    }
    fn items(&mut self, conn: &Connection, ids: &[String]) -> Result<Vec<Card>> {
        let m = &conn.map;
        let mut cols = vec![&m.description, &m.acceptance, &m.owner, &m.status];
        cols.retain(|x| !x.is_empty() && !conn.missing.contains(x));
        cols.sort();
        cols.dedup();
        let res=self.request("query($ids:[ID!]!,$cols:[String!]!){me{id account{id}} items(ids:$ids){id name updated_at board{id} group{id} column_values(ids:$cols){id text}}}",json!({"ids":ids,"cols":cols}))?;
        identity(&res, conn)?;
        let rows = array(&res["items"])?;
        ensure!(
            rows.len() == ids.len() && ids.iter().all(|id| rows.iter().any(|r| r["id"] == *id)),
            "item indisponível ou sem acesso"
        );
        rows.iter().map(|row| card(row, m)).collect()
    }
}
impl Api for Remote<'_> {
    fn connect(&mut self, map: Mapping) -> Result<Connection> {
        ensure!(
            !map.board.is_empty()
                && map.board.bytes().all(|x| x.is_ascii_digit())
                && !map.group.is_empty(),
            "informe board e grupo"
        );
        let res=self.request("query($b:[ID!]!,$g:[String!]!){me{id account{id}} boards(ids:$b){id name groups(ids:$g){id} columns{id type}}}",json!({"b":[map.board],"g":[map.group]}))?;
        let board = &res["boards"][0];
        ensure!(
            board["id"] == map.board && board["groups"][0]["id"] == map.group,
            "board ou grupo indisponível"
        );
        let columns = array(&board["columns"])?;
        let missing = [&map.description, &map.acceptance, &map.owner, &map.status]
            .into_iter()
            .filter(|k| {
                !k.is_empty()
                    && !columns
                        .iter()
                        .any(|c| c["id"] == **k && (*k != &map.status || c["type"] == "status"))
            })
            .cloned()
            .collect();
        Ok(Connection {
            can_publish: true,
            account: text(&res["me"]["account"]["id"])?,
            user: text(&res["me"]["id"])?,
            name: text(&board["name"])?,
            map,
            missing,
            write: false,
        })
    }
    fn page(
        &mut self,
        conn: &Connection,
        cursor: Option<&str>,
        existing: &BTreeMap<String, Card>,
    ) -> Result<Page> {
        let res = if let Some(cur) = cursor {
            self.request("query($cursor:String!){me{id account{id}} next_items_page(cursor:$cursor,limit:50){cursor items{id updated_at}}}",json!({"cursor":cur}))?
        } else {
            self.request("query($b:[ID!]!,$g:[String!]!){me{id account{id}} boards(ids:$b){id groups(ids:$g){id items_page(limit:50){cursor items{id updated_at}}}}}",json!({"b":[conn.map.board],"g":[conn.map.group]}))?
        };
        identity(&res, conn)?;
        let p = if cursor.is_some() {
            &res["next_items_page"]
        } else {
            &res["boards"][0]["groups"][0]["items_page"]
        };
        let mut cards = vec![];
        let mut changed = vec![];
        for row in array(&p["items"])? {
            let id = text(&row["id"])?;
            if let Some(prev) = existing.get(&id)
                && row["updated_at"] == prev.updated
            {
                cards.push(prev.clone())
            } else {
                changed.push(id)
            }
        }
        if !changed.is_empty() {
            cards.extend(self.items(conn, &changed)?);
        }
        Ok(Page {
            cards,
            cursor: p["cursor"].as_str().map(str::to_owned),
        })
    }
    fn item(&mut self, conn: &Connection, id: &str) -> Result<Card> {
        self.items(conn, &[id.to_owned()])?
            .pop()
            .context("card indisponível")
    }
    fn publish(&mut self, conn: &Connection, intent: &Intent) -> Result<()> {
        let id = intent.id.as_str();
        let status = &intent.to;
        let v=self.request("mutation($b:ID!,$id:ID!,$col:String!,$val:JSON!){change_column_value(board_id:$b,item_id:$id,column_id:$col,value:$val,create_labels_if_missing:false){id}}",json!({"b":conn.map.board,"id":id,"col":conn.map.status,"val":json!({"label":status}).to_string()}))?;
        ensure!(
            v["change_column_value"]["id"] == id,
            "confirmação remota indisponível"
        );
        Ok(())
    }
}

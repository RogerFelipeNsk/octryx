//! Cliente JSON-RPC 2.0 sobre Unix socket (NDJSON) para a Control API do `octryxd`.

pub mod actions;
pub mod board;
mod credentials;
pub mod readiness;
pub mod settings;

use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use octryx_core::Event;
use octryx_core::api::{
    METHOD_RUN_LIST, METHOD_SESSION_ATTACH, RunInfo, SESSION_TOKEN_ENV, SessionAttachParams,
};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

#[cfg(target_os = "linux")]
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 107;
#[cfg(not(target_os = "linux"))]
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;

/// Valida que o caminho do Unix socket respeita o limite `SUN_LEN` do sistema operacional.
pub fn validate_socket_path(sock_path: &Path) -> Result<()> {
    let len = sock_path.as_os_str().as_bytes().len();
    if len > MAX_UNIX_SOCKET_PATH_BYTES {
        bail!(
            "caminho do Unix socket '{}' ({len} bytes) é longo demais e excede o limite do sistema de {MAX_UNIX_SOCKET_PATH_BYTES} bytes (SUN_LEN); use --data-dir (ou OCTRYX_DATA_DIR) mais curto",
            sock_path.display()
        );
    }
    Ok(())
}

/// Resolve o `data_dir` padrão conforme E13.
pub fn resolve_data_dir(override_dir: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(dir) = override_dir {
        return Ok(dir);
    }
    let proj = ProjectDirs::from("", "", "octryx")
        .context("não foi possível determinar o diretório de dados padrão do usuário")?;
    Ok(proj.data_local_dir().to_path_buf())
}

/// Mensagem quando o sandbox do harness impede a CLI de falar com o daemon (M3, EXEC-010).
pub const SANDBOX_SOCKET_BLOCKED_MSG: &str = "o sandbox do harness bloqueia o socket do Octryx; use as tools MCP do Octryx (ex.: /status, /dispatch) em vez da CLI";

/// Variável que o Codex define nos comandos que roda dentro do seu sandbox.
const CODEX_SANDBOX_ENV: &str = "CODEX_SANDBOX";

/// O que o ambiente diz sobre estar dentro de um sandbox de harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SandboxEnv {
    /// `CODEX_SANDBOX` definido.
    pub codex_sandbox: bool,
    /// Variável do token de sessão do Octryx presente (processo filho de uma sessão).
    pub octryx_session: bool,
}

impl SandboxEnv {
    /// Lê o ambiente do processo atual.
    #[must_use]
    pub fn from_process() -> Self {
        Self {
            codex_sandbox: std::env::var_os(CODEX_SANDBOX_ENV).is_some(),
            octryx_session: std::env::var_os(SESSION_TOKEN_ENV).is_some(),
        }
    }
}

/// Mapeia a falha de conexão no socket: `EPERM`/`EACCES` dentro de um sandbox de harness vira a
/// mensagem que aponta para as tools MCP. Qualquer outro caso devolve `None` e o erro atual
/// (daemon parado, caminho longo) não muda.
#[must_use]
pub fn sandbox_blocked_message(kind: std::io::ErrorKind, env: SandboxEnv) -> Option<&'static str> {
    (kind == std::io::ErrorKind::PermissionDenied && (env.codex_sandbox || env.octryx_session))
        .then_some(SANDBOX_SOCKET_BLOCKED_MSG)
}

#[derive(Debug, Deserialize)]
struct RpcResponse {
    #[allow(dead_code)]
    jsonrpc: String,
    #[allow(dead_code)]
    id: Value,
    result: Option<Value>,
    error: Option<RpcErrorObj>,
}

#[derive(Debug, Deserialize)]
struct RpcErrorObj {
    code: i64,
    message: String,
    data: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct RpcNotification {
    method: String,
    params: Value,
}

/// Erro retornado pela Control API do daemon.
#[derive(Debug)]
pub struct RemoteRpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl fmt::Display for RemoteRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "erro RPC {}: {}", self.code, self.message)?;
        if let Some(errors) = self
            .data
            .as_ref()
            .and_then(|d| d.get("errors"))
            .and_then(|e| e.as_array())
        {
            for item in errors {
                let field = item.get("field").and_then(|v| v.as_str()).unwrap_or("?");
                let reason = item.get("reason").and_then(|v| v.as_str()).unwrap_or("?");
                write!(f, "\n  - {field}: {reason}")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for RemoteRpcError {}

pub struct ControlClient {
    reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    writer: tokio::net::unix::OwnedWriteHalf,
    next_id: u64,
}

/// Conexão após `session.attach`, pronta para [`octryx_core::api::AttachFrame`].
pub struct AttachConn {
    pub reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    pub writer: tokio::net::unix::OwnedWriteHalf,
}

impl ControlClient {
    /// Conecta ao socket `<data_dir>/octryxd.sock`, com mensagem clara se o caminho for longo demais
    /// ou se o daemon não estiver rodando.
    pub async fn connect(data_dir: &Path) -> Result<Self> {
        Self::connect_with_env(data_dir, SandboxEnv::from_process()).await
    }

    async fn connect_with_env(data_dir: &Path, env: SandboxEnv) -> Result<Self> {
        let sock_path = data_dir.join("octryxd.sock");
        validate_socket_path(&sock_path)?;
        let stream = match UnixStream::connect(&sock_path).await {
            Ok(s) => s,
            Err(err) => {
                if let Some(message) = sandbox_blocked_message(err.kind(), env) {
                    bail!("{message}");
                }
                if err.kind() == std::io::ErrorKind::InvalidInput {
                    bail!(
                        "caminho do Unix socket '{}' inválido ou longo demais para o sistema ({err}); use --data-dir mais curto",
                        sock_path.display()
                    );
                }
                return Err(err).with_context(|| {
                    format!(
                        "daemon octryxd não está rodando (falha ao conectar em '{}'). Inicie com: octryxd --data-dir {}",
                        sock_path.display(),
                        data_dir.display()
                    )
                });
            }
        };
        let (r, w) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(r),
            writer: w,
            next_id: 1,
        })
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await?;

        let mut resp_line = String::new();
        let n = self.reader.read_line(&mut resp_line).await?;
        if n == 0 {
            anyhow::bail!("conexão encerrada pelo daemon sem resposta");
        }
        let resp: RpcResponse = serde_json::from_str(&resp_line)
            .with_context(|| format!("resposta JSON-RPC inválida: {resp_line}"))?;

        if let Some(err) = resp.error {
            return Err(RemoteRpcError {
                code: err.code,
                message: err.message,
                data: err.data,
            }
            .into());
        }
        Ok(resp.result.unwrap_or(Value::Null))
    }

    /// `session.attach`: consome o cliente. O `BufReader` conserva bytes que
    /// vieram colados depois da linha JSON (primeiro `Data` do redesenho).
    pub async fn session_attach(
        mut self,
        params: SessionAttachParams,
    ) -> Result<(Value, AttachConn)> {
        let result = self
            .call(METHOD_SESSION_ATTACH, serde_json::to_value(&params)?)
            .await?;
        Ok((
            result,
            AttachConn {
                reader: self.reader,
                writer: self.writer,
            },
        ))
    }

    pub async fn subscribe_events(
        &mut self,
        filter: &str,
        from_seq: Option<u64>,
        on_event: impl FnMut(Event) -> Result<()>,
    ) -> Result<()> {
        self.start_events(filter, from_seq).await?;
        self.read_events(on_event).await
    }

    /// Aguarda o ACK antes de carregar o estado inicial em outra conexão.
    pub async fn start_events(&mut self, filter: &str, from_seq: Option<u64>) -> Result<()> {
        let params = serde_json::json!({
            "filter": filter,
            "from_seq": from_seq,
        });
        let ack = self.call("events.subscribe", params).await?;
        if ack.get("subscribed").and_then(Value::as_bool) != Some(true) {
            anyhow::bail!("resposta inesperada de events.subscribe: {ack}");
        }

        Ok(())
    }

    /// Consome a assinatura iniciada por start_events até EOF.
    pub async fn read_events(
        &mut self,
        mut on_event: impl FnMut(Event) -> Result<()>,
    ) -> Result<()> {
        let mut line = String::new();
        loop {
            line.clear();
            let n = self.reader.read_line(&mut line).await?;
            if n == 0 {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            let notif: RpcNotification = serde_json::from_str(&line)
                .with_context(|| format!("notificação JSON-RPC inválida: {line}"))?;
            if notif.method == "events.event" {
                let raw_event = notif
                    .params
                    .get("event")
                    .cloned()
                    .context("notificação events.event sem campo 'event'")?;
                let event: Event = serde_json::from_value(raw_event)?;
                on_event(event)?;
            }
        }
        Ok(())
    }
}

/// A execução identifica o projeto e delimita a medição de consumo.
pub async fn delivery_plan(
    client: &mut ControlClient,
    run: &str,
    delivery: Option<&str>,
) -> Result<Value> {
    match delivery {
        Some(id) => {
            client
                .call(
                    "delivery.get",
                    serde_json::json!({
                        "run_id":run, "delivery_id":id
                    }),
                )
                .await
        }
        None => {
            client
                .call("run.delivery", serde_json::json!({"run_id":run}))
                .await
        }
    }
}

pub async fn list_runs(client: &mut ControlClient) -> Result<Vec<RunInfo>> {
    let res = client.call(METHOD_RUN_LIST, serde_json::json!({})).await?;
    serde_json::from_value(res).context("resposta de run.list inválida")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    const IN_CODEX: SandboxEnv = SandboxEnv {
        codex_sandbox: true,
        octryx_session: false,
    };
    const IN_SESSION: SandboxEnv = SandboxEnv {
        codex_sandbox: false,
        octryx_session: true,
    };
    const OUTSIDE: SandboxEnv = SandboxEnv {
        codex_sandbox: false,
        octryx_session: false,
    };

    #[test]
    fn permission_denied_inside_a_sandbox_points_to_the_mcp_tools() {
        for env in [IN_CODEX, IN_SESSION] {
            let msg = sandbox_blocked_message(ErrorKind::PermissionDenied, env).unwrap();
            assert!(
                msg.contains("sandbox do harness bloqueia o socket"),
                "{msg}"
            );
            assert!(msg.contains("tools MCP"), "{msg}");
        }
    }

    #[test]
    fn other_errors_and_other_environments_keep_the_current_error() {
        // daemon parado
        assert_eq!(sandbox_blocked_message(ErrorKind::NotFound, IN_CODEX), None);
        assert_eq!(
            sandbox_blocked_message(ErrorKind::ConnectionRefused, IN_SESSION),
            None
        );
        // sem sandbox: erro de permissão comum não é reinterpretado
        assert_eq!(
            sandbox_blocked_message(ErrorKind::PermissionDenied, OUTSIDE),
            None
        );
    }

    #[tokio::test]
    async fn connect_reports_sandbox_message_only_inside_a_sandbox() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new()
            .prefix("oc")
            .tempdir_in("/tmp")
            .unwrap();
        let sock = dir.path().join("octryxd.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        // Sem permissão no arquivo do socket, `connect` falha com EACCES (como o sandbox faz).
        std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::os::unix::net::UnixStream::connect(&sock).is_ok() {
            return; // executando como root: a permissão não bloqueia
        }

        let err = ControlClient::connect_with_env(dir.path(), IN_CODEX)
            .await
            .err()
            .expect("deveria falhar");
        assert_eq!(err.to_string(), SANDBOX_SOCKET_BLOCKED_MSG);

        let err = ControlClient::connect_with_env(dir.path(), OUTSIDE)
            .await
            .err()
            .expect("deveria falhar");
        assert!(
            !err.to_string().contains("sandbox do harness"),
            "fora do sandbox o erro não muda: {err}"
        );
    }

    #[tokio::test]
    async fn connect_keeps_the_daemon_stopped_error_inside_a_sandbox() {
        let dir = tempfile::Builder::new()
            .prefix("oc")
            .tempdir_in("/tmp")
            .unwrap();
        let err = ControlClient::connect_with_env(dir.path(), IN_CODEX)
            .await
            .err()
            .expect("deveria falhar");
        let msg = format!("{err:#}");
        assert!(msg.contains("não está rodando"), "{msg}");
        assert!(!msg.contains("sandbox do harness"), "{msg}");
    }

    #[tokio::test]
    async fn connect_distinguishes_overlong_socket_path_from_daemon_stopped() {
        let long_dir = PathBuf::from("a".repeat(MAX_UNIX_SOCKET_PATH_BYTES + 10));
        let err = match ControlClient::connect(&long_dir).await {
            Ok(_) => panic!("deveria rejeitar caminho longo"),
            Err(e) => e,
        };
        let msg = err.to_string();
        assert!(msg.contains("longo demais"), "mensagem: {msg}");
        assert!(msg.contains("SUN_LEN"), "mensagem: {msg}");
        assert!(
            !msg.contains("não está rodando"),
            "não deveria dizer que daemon não está rodando: {msg}"
        );
    }
}

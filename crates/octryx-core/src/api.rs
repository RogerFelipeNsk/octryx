//! Contrato da Control API para sessões de agente, hooks e `attach` (EXEC-004).
//!
//! Criado pelo lead antes de abrir as trilhas paralelas: o daemon (`octryxd`, Trilha A)
//! implementa o lado servidor e a CLI (`octryx`, Trilha B) o lado cliente. Mudanças aqui
//! só pelo lead. Ver `docs/architecture.md` §9, §10, §12 e D25.

use std::{collections::BTreeMap, path::PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    domain::{MessageKind, MessageRefs, Task},
    ids::{EventId, RunId, SessionId, TaskId},
    session::{SessionRole, SessionState, StateChange},
};

/// `session.spawn`: sobe uma sessão de agente.
pub const METHOD_SESSION_SPAWN: &str = "session.spawn";
/// `session.list`: lista sessões (ativas e encerradas).
pub const METHOD_SESSION_LIST: &str = "session.list";
/// `session.get`: detalhes de uma sessão.
pub const METHOD_SESSION_GET: &str = "session.get";
/// `session.kill`: encerra uma sessão.
pub const METHOD_SESSION_KILL: &str = "session.kill";
/// `session.attach`: depois da resposta, a conexão passa a usar [`AttachFrame`].
pub const METHOD_SESSION_ATTACH: &str = "session.attach";
/// `hook.report`: evento de hook de harness repassado por `octryx hook`.
pub const METHOD_HOOK_REPORT: &str = "hook.report";

/// Sessão não encontrada.
pub const ERR_SESSION_NOT_FOUND: i64 = -32010;
/// Falha ao preparar ou subir a sessão (perfil inválido, adapter, PTY).
pub const ERR_SPAWN_FAILED: i64 = -32011;
/// Token de sessão ausente ou inválido em `hook.report`.
pub const ERR_INVALID_TOKEN: i64 = -32012;
/// Operação exige sessão viva, mas ela já terminou.
pub const ERR_SESSION_EXITED: i64 = -32013;

/// Tipo de isolamento de sistema aplicado a uma sessão.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionSandboxKind {
    /// Sandbox Seatbelt do macOS.
    MacosSeatbelt,
    /// Sandbox Landlock do Linux.
    LinuxLandlock,
    /// Sandbox nativo do próprio harness (ex.: Codex com `workspace-write` ou `read-only`).
    Harness,
    /// Nenhum sandbox de sistema aplicado.
    #[default]
    None,
}

/// Informação de auditoria sobre o sandbox aplicado à sessão.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSandbox {
    pub kind: SessionSandboxKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Nome da variável de ambiente com o token da sessão (D11, §15).
pub const SESSION_TOKEN_ENV: &str = "OCTRYX_SESSION_TOKEN";

/// Parâmetros de `session.spawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionSpawnParams {
    /// Perfil de agente (`claude`, `codex`, `agy`, `cursor` ou outro do `octryx.toml`).
    pub profile: String,
    /// Papel da sessão.
    pub role: SessionRole,
    /// Diretório de trabalho (worktree).
    pub workdir: PathBuf,
    /// Id desejado; o daemon gera um quando ausente.
    #[serde(default)]
    pub session_id: Option<SessionId>,
    /// Task atendida, quando houver.
    #[serde(default)]
    pub task_id: Option<TaskId>,
    /// Argumentos extras repassados ao harness.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Valores de ambiente vindos do terminal do usuário. O daemon só usa os nomes
    /// permitidos em `env_allow` do perfil (F3); o resto é descartado.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Tamanho inicial do PTY.
    pub cols: u16,
    /// Tamanho inicial do PTY.
    pub rows: u16,
    /// O `workdir` é um worktree criado/gerenciado pelo Octryx para esta sessão (D27):
    /// só nesse caso o modal "confiar nesta pasta?" é aceito automaticamente.
    #[serde(default)]
    pub managed_worktree: bool,
    /// Desliga o sandbox de SO para o lead desta run (aceito só para lead em chamada humana).
    #[serde(default)]
    pub no_sandbox: bool,
}

/// Resultado de `session.spawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpawnResult {
    /// Id da sessão criada.
    pub session_id: SessionId,
    /// PID do processo do harness.
    pub pid: u32,
    /// Id de sessão do próprio harness, quando já conhecido no spawn.
    pub native_session_id: Option<String>,
    /// Avisos do adapter (arquivo do usuário preservado, versão diferente da testada…).
    pub warnings: Vec<String>,
}

/// Resultado de `system.ping` e `octryx status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemPingResult {
    /// Versão do daemon.
    pub version: String,
    /// Tempo ativo do daemon, em milissegundos.
    pub uptime_ms: u64,
    /// Diretório de dados do daemon.
    pub data_dir: PathBuf,
    /// PID do processo do daemon.
    pub pid: u32,
    /// Caminho do executável na subida do daemon (ausente em daemons antigos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe_path: Option<PathBuf>,
    /// Identidade do executável (`dev:ino:size:mtime.nsec`) na subida (ausente em daemons antigos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exe_id: Option<String>,
    /// Tempo acumulado de CPU do processo do daemon, em microssegundos (ausente em daemons antigos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_time_us: Option<u64>,
}

/// Identidade estável do arquivo executável em sistemas Unix (`dev:ino:size:mtime.nsec`).
#[cfg(unix)]
#[must_use]
pub fn executable_identity(path: &std::path::Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some(format!(
        "{}:{}:{}:{}.{:09}",
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec()
    ))
}

/// Visão de uma sessão (`session.get`, itens de `session.list` e projeção `sessions`, D25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// Função e ações efetivas congeladas na abertura da sessão.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permissions: Vec<String>,
    /// Id da sessão.
    pub session_id: SessionId,
    /// Perfil usado.
    pub profile: String,
    /// Adapter usado (`claude-code`, `codex`, `antigravity`, `pty-generic`).
    pub adapter: String,
    /// Papel.
    pub role: SessionRole,
    /// Estado atual.
    pub state: SessionState,
    /// PID do harness (enquanto viva).
    pub pid: Option<u32>,
    /// Diretório de trabalho.
    pub workdir: PathBuf,
    /// Task atendida.
    pub task_id: Option<TaskId>,
    /// Id de sessão do harness.
    pub native_session_id: Option<String>,
    /// Início.
    pub started_at: DateTime<Utc>,
    /// Fim, se encerrada.
    pub ended_at: Option<DateTime<Utc>>,
    /// Motivo do fim (`exit`, `killed`, `daemon_restart`…), se encerrada.
    pub end_reason: Option<String>,
    /// Último aviso operacional observado na tela do harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Sandbox de sistema aplicado a esta sessão.
    #[serde(default)]
    pub sandbox: SessionSandbox,
    /// Clientes `attach` conectados agora.
    pub attached_clients: u32,
}

/// Payload de `agents.<id>.hook_failure` (R1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookFailurePayload {
    /// Categoria: `blocked` ou `failed`.
    pub kind: String,
    /// Primeira linha do detalhe do hook.
    pub detail: String,
    /// Harness que apresentou o aviso.
    pub harness: String,
}

/// Payload de `agents.<id>.turn_failed` (turno encerrado por erro de API).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTurnFailedPayload {
    /// Tipo do erro (`rate_limit`, `authentication_failed`, `billing_error`, ...).
    pub error: String,
    /// Resumo curto da falha / mensagem do harness (dado não confiável, até 300 caracteres).
    pub detail: String,
    /// Harness que reportou a falha.
    pub harness: String,
}

impl AgentTurnFailedPayload {
    /// Reconhece a falha de gravação reportada pelo Claude, inclusive como invalid_request.
    pub fn claude_keychain_failure(harness: &str, detail: &str) -> bool {
        harness == "claude-code" && detail.contains("can't save to the Keychain")
    }

    /// Texto curto exibido em `SessionInfo.warning`.
    #[must_use]
    pub fn warning_text(&self) -> String {
        if Self::claude_keychain_failure(&self.harness, &self.detail) {
            return "Claude não conseguiu salvar o login no Chaves do macOS (Keychain). O sandbox pode bloquear a gravação mesmo com o chaveiro desbloqueado. Use Ctrl-] r no terminal do Claude ou execute claude auth login fora do Octryx. Consulte claude doctor se persistir. Não repita /login na sessão bloqueada. Para renovar antes de retomar o lead, use octryx claude --renew-login --resume ID_DA_RUN em terminal humano.".into();
        }
        if self.detail.is_empty() {
            format!("erro de API ({})", self.error)
        } else {
            format!("erro de API ({}): {}", self.error, self.detail)
        }
    }
}

/// Parâmetros de `session.get`, `session.kill` e `session.attach` identificam a sessão assim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRef {
    /// Id da sessão.
    pub session_id: SessionId,
}

/// Parâmetros de `session.list`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionListParams {
    /// Incluir sessões encerradas.
    #[serde(default)]
    pub include_exited: bool,
}

/// Parâmetros de `session.kill`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionKillParams {
    /// Id da sessão.
    pub session_id: SessionId,
    /// Prazo entre `SIGTERM` e `SIGKILL`, em ms (padrão do daemon se ausente).
    #[serde(default)]
    pub grace_ms: Option<u64>,
}

/// Parâmetros de `session.attach`. A resposta é `SessionInfo`; em seguida a conexão
/// passa a trafegar [`AttachFrame`], começando por um `Data` com o redesenho da tela.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionAttachParams {
    /// Id da sessão.
    pub session_id: SessionId,
    /// Tamanho do terminal do cliente.
    pub cols: u16,
    /// Tamanho do terminal do cliente.
    pub rows: u16,
}

/// Parâmetros de `hook.report`, enviados por `octryx hook <harness> <evento>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookReportParams {
    /// Valor de `OCTRYX_SESSION_TOKEN` no ambiente do hook. Identifica a sessão.
    pub token: String,
    /// Harness (`claude-code`, `codex`, `antigravity`).
    pub harness: String,
    /// Nome do evento (`Stop`, `PreInvocation`, `notify`…).
    pub event: String,
    /// JSON recebido do harness (stdin do hook ou argv do `notify` do Codex).
    pub payload: serde_json::Value,
}

/// Decisão da política de comandos para um hook de pré-execução (D26).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookAction {
    /// Pode executar.
    Allow,
    /// Bloqueado pela política.
    Deny,
    /// Precisa de aprovação humana: o daemon abre um pedido na fila (`approval.*`) e segura a
    /// resposta do hook até a decisão; sem decisão em `policy.approval_timeout_seconds`, vira bloqueio.
    Ask,
}

/// Decisão devolvida em `hook.report` para eventos de pré-execução (`PreToolUse`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookDecision {
    /// Ação.
    pub action: HookAction,
    /// Motivo legível, mostrado ao agente quando bloqueado.
    pub reason: String,
    /// Regra da política que decidiu, quando houver.
    pub rule: Option<String>,
}

/// Resultado de `hook.report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookReportResult {
    /// Sessão identificada pelo token.
    pub session_id: SessionId,
    /// Mudança de estado provocada pelo evento, se houve.
    pub state_change: Option<StateChange>,
    /// Decisão da política, para eventos de pré-execução (D26).
    #[serde(default)]
    pub decision: Option<HookDecision>,
}

/// Payload de `agents.<id>.spawned` (D25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSpawnedPayload {
    /// Visão inicial da sessão.
    pub session: SessionInfo,
    /// Programa executado.
    pub program: String,
    /// Argumentos (sanitizados: sem valores de segredo).
    pub args: Vec<String>,
    /// Só os **nomes** das variáveis de ambiente passadas (nunca os valores).
    pub env_keys: Vec<String>,
    /// Versão do harness, quando verificada.
    pub harness_version: Option<String>,
    /// Modelo, quando conhecido.
    pub model: Option<String>,
    /// Sandbox aplicado ao processo no spawn.
    #[serde(default)]
    pub sandbox: SessionSandbox,
}

/// Payload de `agents.<id>.state_changed` (D25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStateChangedPayload {
    /// Estado anterior.
    pub from: SessionState,
    /// Mudança detectada.
    pub change: StateChange,
}

/// Payload de `agents.<id>.exited` (D25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExitedPayload {
    /// Código de saída, quando conhecido.
    pub exit_code: Option<i32>,
    /// Motivo (`exit`, `killed`, `daemon_restart`…).
    pub reason: String,
}

/// Payload de `agents.<id>.startup_dialog` (D27).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStartupDialogPayload {
    /// Tipo do modal.
    pub kind: crate::session::StartupDialogKind,
    /// `responded` (resposta automática aplicada) ou `escalated` (virou `NeedsAttention`).
    pub action: String,
    /// Detalhe.
    pub detail: String,
}

/// Payload de `agents.<id>.command_decision` (D26).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCommandDecisionPayload {
    /// Ferramenta do harness (`Bash`, `Edit`…).
    pub tool: String,
    /// Resumo do comando ou alvo, truncado e sem segredos.
    pub summary: String,
    /// Decisão.
    pub decision: HookDecision,
}

/// Payload de `agents.<id>.undo_checkpoint`: ponto de retorno criado antes de comando que apaga.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentUndoCheckpointPayload {
    /// Ref criada (`refs/octryx/undo/<sessão>/<n>`).
    #[serde(rename = "ref")]
    pub ref_name: String,
    /// Comando mascarado e truncado.
    pub command: String,
    /// Horário da criação.
    pub at: DateTime<Utc>,
}

// ---------------------------------------------------------------------------
// Fase 3 — comunicação entre agentes (EXEC-006). Todos os métodos abaixo são
// chamados pelo servidor MCP (`octryx mcp`) em nome de uma sessão, autenticada
// pelo token. O daemon decide o papel e aplica o catálogo de tools (§10).
// ---------------------------------------------------------------------------

/// `agent.whoami`: identidade e tools permitidas para o token.
pub const METHOD_AGENT_WHOAMI: &str = "agent.whoami";
/// `msg.send`: mensagem direta (ou pergunta, com `expects_reply`).
pub const METHOD_MSG_SEND: &str = "msg.send";
/// `msg.reply`: resposta a uma pergunta (`correlation_id` = id da pergunta).
pub const METHOD_MSG_REPLY: &str = "msg.reply";
/// `inbox.read`: lê mensagens pendentes da sessão.
pub const METHOD_INBOX_READ: &str = "inbox.read";
/// `inbox.ack`: confirma mensagens lidas.
pub const METHOD_INBOX_ACK: &str = "inbox.ack";
/// `events.wait`: espera ativa (long-poll) por mensagens, opcionalmente por correlação.
pub const METHOD_EVENTS_WAIT: &str = "events.wait";
/// `agent.task_create`: o lead pede ao Core a criação de uma task.
pub const METHOD_AGENT_TASK_CREATE: &str = "agent.task_create";
/// `agent.task_update_base`: o lead atualiza a base dos diffs de uma task após merge ou rebase.
pub const METHOD_AGENT_TASK_UPDATE_BASE: &str = "agent.task_update_base";
/// `agent.spawn`: o lead pede ao Core um worker num worktree gerenciado.
pub const METHOD_AGENT_SPAWN: &str = "agent.spawn";
/// Operação GitHub vinculada à sessão do lead.
pub const METHOD_AGENT_FLOW: &str = "agent.flow";
/// Operações do GitHub.
pub const METHOD_AGENT_GITHUB: &str = "agent.github";
/// Habilita o GitHub para uma sessão e um repositório por ação humana.
pub const METHOD_GITHUB_ENABLE: &str = "github.enable";
/// Consulta paginada de um parecer da run do lead.
pub const METHOD_AGENT_REVIEW: &str = "agent.review";
/// `agent.status`: sessões visíveis para a sessão.
pub const METHOD_AGENT_STATUS: &str = "agent.status";
/// `agent.playbook`: playbook congelado da run e perfis disponíveis (lead).
pub const METHOD_AGENT_PLAYBOOK: &str = "agent.playbook";

/// Papel sem permissão para a tool/método.
pub const ERR_FORBIDDEN: i64 = -32014;
/// Guardrail disparou (profundidade causal, taxa de mensagens).
pub const ERR_GUARDRAIL: i64 = -32015;

/// Nomes das tools MCP do Octryx (§10).
pub mod tools {
    /// Mensagem direta.
    pub const SEND: &str = "send";
    /// Pergunta com resposta esperada.
    pub const ASK: &str = "ask";
    /// Resposta a uma pergunta.
    pub const REPLY: &str = "reply";
    /// Lê o inbox.
    pub const READ_INBOX: &str = "read_inbox";
    /// Confirma mensagens.
    pub const ACK: &str = "ack";
    /// Espera ativa.
    pub const WAIT_FOR_EVENTS: &str = "wait_for_events";
    /// Cria task (lead).
    pub const CREATE_TASK: &str = "create_task";
    /// Atualiza a base dos diffs de uma task (lead).
    pub const UPDATE_TASK_BASE: &str = "update_task_base";
    /// Sobe worker (lead).
    pub const SPAWN_AGENT: &str = "spawn_agent";
    /// Operações GitHub mediadas pelo daemon (lead).
    pub const FLOW: &str = "flow";
    /// GitHub mediado pelo daemon.
    pub const GITHUB: &str = "github";
    /// Consulta parecer de revisão (lead).
    pub const READ_REVIEW: &str = "read_review";
    /// Situação de sessões.
    pub const STATUS: &str = "status";
    /// Entrega da rodada (worker): o Core roda os checks e a revisão (Fase 4a).
    pub const SUBMIT: &str = "submit";
    /// Progresso informativo (worker).
    pub const REPORT_PROGRESS: &str = "report_progress";
    /// Pausa a run (lead, Fase 4b).
    pub const PAUSE_RUN: &str = "pause_run";
    /// Encerra a run (lead, Fase 4b).
    pub const END_RUN: &str = "end_run";
    /// Confirma o handoff durante a pausa (lead e worker, Fase 4b).
    pub const HANDOFF_DONE: &str = "handoff_done";
    /// Lê o playbook congelado da run e os perfis disponíveis (lead).
    pub const GET_PLAYBOOK: &str = "get_playbook";
}

/// Tools permitidas por papel (§10). O daemon é a fonte de verdade; o servidor MCP
/// só expõe o que vier em `agent.whoami`.
#[must_use]
pub fn tools_for_role(role: SessionRole) -> &'static [&'static str] {
    use tools::*;
    match role {
        SessionRole::Lead => &[
            SEND,
            ASK,
            REPLY,
            READ_INBOX,
            ACK,
            WAIT_FOR_EVENTS,
            CREATE_TASK,
            READ_REVIEW,
            GITHUB,
            UPDATE_TASK_BASE,
            SPAWN_AGENT,
            STATUS,
            PAUSE_RUN,
            END_RUN,
            HANDOFF_DONE,
            GET_PLAYBOOK,
        ],
        SessionRole::Worker => &[
            SEND,
            ASK,
            REPLY,
            READ_INBOX,
            ACK,
            WAIT_FOR_EVENTS,
            STATUS,
            SUBMIT,
            REPORT_PROGRESS,
            HANDOFF_DONE,
        ],
        SessionRole::Reviewer => &[],
    }
}

/// Endereço especial: o lead da run da sessão (para workers).
pub const ADDR_LEAD: &str = "lead";
/// Endereço especial: o humano.
pub const ADDR_HUMAN: &str = "human";

/// Parâmetros só com o token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenParams {
    /// Token da sessão (`OCTRYX_SESSION_TOKEN`).
    pub token: String,
}

/// Resultado de `agent.whoami`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmIResult {
    /// Sessão do token.
    pub session_id: SessionId,
    /// Papel.
    pub role: SessionRole,
    /// Sessão lead da run, quando houver (para workers).
    pub lead_session_id: Option<SessionId>,
    /// Tools permitidas.
    pub tools: Vec<String>,
    /// Ações concedidas pela função (`allow` + `ask`). Ausente no modo legado ou em
    /// daemons antigos: nesse caso nenhum enum de ação é filtrado.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_actions: Option<Vec<String>>,
}

/// Perfil disponível na configuração congelada da run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookProfile {
    /// Nome do perfil em `[agents.<nome>]`.
    pub name: String,
    /// Adapter do harness (ex.: `claude-code`, `codex`, `antigravity`).
    pub adapter: String,
    /// Modelo configurado, se houver.
    pub model: Option<String>,
    /// Esforço configurado, se houver.
    pub effort: Option<String>,
}

/// Resultado de `agent.playbook` (tool `get_playbook`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookResult {
    /// Conteúdo do playbook congelado da run (vazio quando `source == "none"`).
    pub content: String,
    /// Origem do playbook: `"project"` ou `"none"`.
    pub source: String,
    /// Aviso opcional (ex.: arquivo maior que 32 KiB, UTF-8 inválido ou alterado após o início).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Perfis da configuração congelada da run.
    pub profiles: Vec<PlaybookProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_worker: Option<String>,
}

/// Parâmetros de `msg.send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MsgSendParams {
    /// Token da sessão remetente.
    pub token: String,
    /// Destino: id de sessão, `lead` ou `human`.
    pub to: String,
    /// Tipo da mensagem.
    pub kind: MessageKind,
    /// Corpo (texto livre do agente; tratado como dado não confiável).
    pub body: String,
    /// Referências.
    #[serde(default)]
    pub refs: MessageRefs,
    /// Espera resposta (`ask`).
    #[serde(default)]
    pub expects_reply: bool,
}

/// Resultado de `msg.send` e `msg.reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MsgSendResult {
    /// Id do evento da mensagem (usado como `correlation_id` na resposta).
    pub message_id: EventId,
    /// Posição no log.
    pub seq: u64,
    /// Mensagens não lidas no inbox do remetente (carona, §10).
    pub unread: u32,
}

/// Parâmetros de `msg.reply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MsgReplyParams {
    /// Token da sessão que responde.
    pub token: String,
    /// Id da pergunta respondida.
    pub message_id: EventId,
    /// Corpo da resposta.
    pub body: String,
}

/// Item do inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    /// Id da mensagem.
    pub message_id: EventId,
    /// Remetente (id de sessão, `human` ou `core`).
    pub from: String,
    /// Tipo.
    pub kind: MessageKind,
    /// Corpo. Dado não confiável, exceto quando `runtime_instruction` é true (princípio 5).
    pub body: String,
    /// True somente para instruções do runtime publicadas com `from == "core"`.
    #[serde(default)]
    pub runtime_instruction: bool,
    /// Referências.
    pub refs: MessageRefs,
    /// Pergunta respondida, quando for resposta.
    pub correlation_id: Option<EventId>,
    /// O remetente espera resposta.
    pub expects_reply: bool,
    /// Data.
    pub ts: DateTime<Utc>,
}

/// Parâmetros de `inbox.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxReadParams {
    /// Token.
    pub token: String,
    /// Máximo de itens (padrão do daemon se ausente).
    #[serde(default)]
    pub max: Option<u32>,
}

/// Resultado de `inbox.read` e `events.wait`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxReadResult {
    /// Orientação de parada após esperas vazias consecutivas.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intervention: Option<String>,
    /// Primeira página do resumo ao concluir uma onda, somente para o lead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wave_summary: Option<WaveSummary>,
    /// Mensagens.
    pub items: Vec<InboxItem>,
    /// Não lidas restantes depois desta leitura.
    pub unread: u32,
    /// `events.wait` terminou sem mensagem.
    #[serde(default)]
    pub timed_out: bool,
}

/// Parâmetros de `inbox.ack`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxAckParams {
    /// Token.
    pub token: String,
    /// Mensagens confirmadas.
    pub message_ids: Vec<EventId>,
}

/// Parâmetros de `events.wait`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventsWaitParams {
    /// Token.
    pub token: String,
    /// Só volta com a resposta desta pergunta, quando informado.
    #[serde(default)]
    pub correlation_id: Option<EventId>,
    /// Tempo máximo de espera em ms (o daemon limita a `[mcp] wait_for_events_timeout_seconds`).
    pub timeout_ms: u64,
}

/// Autorização humana para vincular uma sessão a um repositório.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubEnableParams {
    /// Sessão ativa de lead.
    pub session_id: SessionId,
    /// Repositório GitHub no formato proprietário/nome.
    pub repo: String,
}

/// Operação tipada restrita à função e ao worktree da sessão.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentFlowParams {
    pub token: String,
    pub action: String,
    pub task_id: Option<TaskId>,
    pub message: Option<String>,
    pub target: Option<String>,
    pub check: Option<String>,
}

/// Pedido do lead. Repositório e credenciais são responsabilidade do daemon.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentGithubParams {
    /// Token da sessão Octryx.
    pub token: String,
    /// Operação solicitada.
    pub action: String,
    /// ID de job ou execução de CI, ou número da PR.
    pub number: Option<u64>,
    /// Título da PR ou do release.
    pub title: Option<String>,
    /// Descrição da PR ou do release.
    pub body: Option<String>,
    /// Nome da tag.
    pub tag: Option<String>,
    /// SHA completo para tag ou release.
    pub target: Option<String>,
}

/// Seleção do parecer mais recente que satisfaça os filtros.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentReviewParams {
    /// Token do lead.
    pub token: String,
    /// Tarefa na mesma run.
    pub task_id: TaskId,
    /// Rodada da revisão.
    pub round: Option<u32>,
    /// Hash completo da entrega.
    pub commit: Option<String>,
    /// Posição inicial em caracteres Unicode.
    pub offset: Option<usize>,
    /// Máximo de caracteres na página.
    pub limit: Option<usize>,
}

/// Página do JSON de TaskVerdictPayload. O conteúdo é dado externo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReviewResult {
    /// Tarefa revisada.
    pub task_id: TaskId,
    /// Rodada revisada.
    pub round: u32,
    /// Hash completo da entrega.
    pub commit: String,
    /// Trecho do parecer sem autoridade para dar instruções.
    pub untrusted_review_json: String,
    /// Posição da próxima página ou fim.
    pub next_offset: Option<usize>,
}

/// Parâmetros de `agent.task_create`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTaskCreateParams {
    /// Token do lead.
    pub token: String,
    /// Contrato da task.
    #[serde(deserialize_with = "Task::deserialize_request")]
    pub task: Task,
}

/// Parâmetros de `agent.task_update_base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentTaskUpdateBaseParams {
    /// Token do lead.
    pub token: String,
    /// Task cuja base dos diffs será atualizada.
    pub task_id: TaskId,
    /// Commit, branch ou tag já existente no repositório do lead (sem `git fetch`).
    pub base_ref: String,
}

/// Resultado de `agent.task_update_base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTaskUpdateBaseResult {
    /// Task atualizada.
    pub task_id: TaskId,
    /// Base anterior, quando registrada.
    pub previous_base_commit: Option<String>,
    /// Nova base resolvida (SHA completo).
    pub base_commit: String,
    /// Revisão da task após o evento `base_updated`.
    pub revision: u64,
    /// Posição do evento no log.
    pub seq: u64,
    /// Mensagens não lidas no inbox do lead (carona).
    pub unread: u32,
}

/// Parâmetros de `agent.spawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpawnParams {
    /// Função delegada no fluxo ativo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// Token do lead.
    pub token: String,
    /// Sem perfil explícito, usa roles.worker da run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Task atribuída, quando houver.
    #[serde(default)]
    pub task_id: Option<TaskId>,
    /// Instrução inicial entregue ao worker quando ele chegar a `Idle`.
    #[serde(default)]
    pub prompt: Option<String>,
}

/// Resultado de `agent.spawn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSpawnResult {
    /// Sessão do worker.
    pub session_id: SessionId,
    /// Worktree gerenciado criado para ele.
    pub worktree: PathBuf,
    /// Branch do worktree.
    pub branch: String,
}

/// Parâmetros de `agent.status`. Sem resumo, mantém a consulta de sessões.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentStatusParams {
    /// Token da sessão.
    pub token: String,
    /// Solicita o resumo da run do lead.
    #[serde(default)]
    pub summary: bool,
    /// Posição inicial na lista de tarefas.
    pub offset: Option<usize>,
}

/// Resumo paginado do estado atual da run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveSummary {
    /// Total de tarefas da execução.
    pub total: usize,
    /// Tarefas que ainda não chegaram a um estado terminal.
    pub pending: usize,
    /// Tarefas da página, mais recentes primeiro.
    pub tasks: Vec<WaveTask>,
    /// Próxima posição para status(summary=true).
    pub next_offset: Option<usize>,
    /// Orientação do runtime para a retomada.
    pub next_action: String,
}

/// Referências ao contrato, à entrega e à decisão no log da tarefa.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveTask {
    /// Quantidade de comandos da entrega, sem argumentos ou saída.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_count: Option<usize>,
    /// Motivo da intervenção, sem reproduzir texto livre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<String>,
    /// Indica que faltam eventos para reconstruir a decisão.
    #[serde(default)]
    pub incomplete_history: bool,
    /// Chave do contrato integral em octryx task show.
    pub task_id: TaskId,
    /// Objetivo abreviado do contrato, sempre dado externo.
    pub untrusted_goal: Option<String>,
    /// Estado atual da tarefa.
    pub status: crate::TaskStatus,
    /// Rodada atual.
    pub round: u32,
    /// Último commit entregue.
    pub commit: Option<String>,
    /// Resultado dos checks desta entrega, se disponível.
    pub checks_passed: Option<bool>,
}

/// Resultado de `agent.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStatusResult {
    /// Projeto selecionado no workspace da execução.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Sessões da run.
    pub sessions: Vec<SessionInfo>,
    /// Run associada à sessão do lead, quando o agente pertence a uma run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// Payload de `agents.<id>.message_delivered` (§10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessageDeliveredPayload {
    /// Mensagem.
    pub message_id: EventId,
    /// Canal: `inject` (notificação no terminal), `piggyback` (contador em resposta de tool),
    /// `wait` (retorno de `events.wait`) ou `read` (lida pelo inbox).
    pub channel: String,
}

// ---------------------------------------------------------------------------
// Fase 4a — ciclo de execução e revisão (EXEC-007).
// ---------------------------------------------------------------------------

/// `task.signal`: sinal de entrega/progresso de um worker (tools `submit`, `report_progress`
/// e o hook `post-commit` do worktree gerenciado, via `octryx signal`).
pub const METHOD_TASK_SIGNAL: &str = "task.signal";
/// `task.resume`: reabre uma task bloqueada por ação humana.
pub const METHOD_TASK_RESUME: &str = "task.resume";
/// Encerra o daemon somente se estiver ocioso, sem interromper sessões.
pub const METHOD_SYSTEM_STOP_IDLE: &str = "system.stop_idle";
/// `system.stop_all`: kill switch (encerra todas as sessões do daemon).
pub const METHOD_SYSTEM_STOP_ALL: &str = "system.stop_all";

/// Sinal enviado por um worker sobre a task dele.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskSignal {
    /// Entrega da rodada: commit feito no worktree.
    Submitted {
        /// Hash do commit entregue.
        commit: String,
        /// Resumo do worker (dado não confiável).
        #[serde(default)]
        summary: Option<String>,
    },
    /// Progresso informativo (não muda estado).
    Progress {
        /// Nota.
        note: String,
    },
    /// O worker não consegue continuar.
    Blocked {
        /// Motivo.
        reason: String,
    },
}

/// Parâmetros de `task.signal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSignalParams {
    /// Token da sessão do worker; a task é a atribuída a ela.
    pub token: String,
    /// Sinal.
    pub signal: TaskSignal,
}

/// Parâmetros de `task.resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskResumeParams {
    pub task_id: TaskId,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Resultado de `task.resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResumeResult {
    pub revision: u64,
    pub seq: u64,
}

/// Resultado de `task.signal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSignalResult {
    /// Task afetada.
    pub task_id: TaskId,
    /// Estado da task depois do sinal.
    pub status: crate::domain::TaskStatus,
    /// Rodada atual.
    pub round: u32,
    /// Entrega já recebida.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub already_received: bool,
}

/// Resultado de um comando de check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    /// Comando executado (do contrato da task).
    pub command: String,
    /// Passou.
    pub ok: bool,
    /// Código de saída (ausente em timeout).
    pub exit_code: Option<i32>,
    /// Duração.
    pub duration_ms: u64,
    /// Últimas linhas da saída (sanitizadas).
    pub output_tail: String,
    /// Estourou o timeout.
    #[serde(default)]
    pub timed_out: bool,
}

/// Payload de `tasks.<id>.checks.passed` e `tasks.<id>.checks.failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskChecksPayload {
    /// Rodada.
    pub round: u32,
    /// Commit verificado.
    pub commit: String,
    /// Resultado de cada comando.
    pub results: Vec<CheckResult>,
    /// Arquivos alterados fora de `allowed_paths`.
    pub scope_violations: Vec<String>,
    /// Achados da varredura de dados sensíveis (`arquivo:linha [tipo]`, sem o valor).
    pub sensitive_findings: Vec<String>,
    /// Hash do diff da rodada (guardrail "sem progresso").
    pub diff_hash: String,
    /// Assinatura da falha, quando falhou (guardrail "erro repetido").
    pub failure_signature: Option<String>,
}

/// Payload de `tasks.<id>.approved` e `tasks.<id>.changes_requested` vindos da revisão.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskVerdictPayload {
    /// Rodada.
    pub round: u32,
    /// Veredito validado.
    pub verdict: crate::domain::Verdict,
    /// Perfil do revisor.
    pub reviewer_profile: String,
    /// Tentativas até um veredito válido.
    pub attempts: u32,
}

/// Payload de `tasks.<id>.escalated` e `tasks.<id>.blocked` disparados por guardrail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskGuardrailPayload {
    /// Guardrail (`max_rounds`, `round_timeout`, `total_time`, `no_progress`,
    /// `repeated_failure`, `oscillation`, `invalid_verdict`, `stop_all`…).
    pub guardrail: String,
    /// Motivo legível.
    pub reason: String,
    /// Rodada.
    pub round: u32,
}

// ---------------------------------------------------------------------------
// Fase 4b — ciclo de vida da run: pausa, checkpoint, retomada e fim (EXEC-008, §13).
// Uma run é o lead e os workers que ele criou; `run_id` = `run-<sessão do lead>`.
// ---------------------------------------------------------------------------

/// `run.list`: runs conhecidas (ativas, pausadas e encerradas).
pub const METHOD_RUN_LIST: &str = "run.list";
/// `run.get`: detalhes de uma run, com o manifesto quando pausada.
pub const METHOD_RUN_GET: &str = "run.get";
/// `run.pause`: pausa graciosa (§13).
pub const METHOD_RUN_PAUSE: &str = "run.pause";
/// `run.resume`: retomada de uma run pausada.
pub const METHOD_RUN_RESUME: &str = "run.resume";
/// `run.end`: encerra a run sem intenção de retomar.
pub const METHOD_RUN_END: &str = "run.end";
/// `agent.handoff_done`: o agente confirma que escreveu o handoff.
pub const METHOD_AGENT_HANDOFF_DONE: &str = "agent.handoff_done";

/// Estado de uma run (§13).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RunStatus {
    /// Em andamento.
    Active,
    /// Pausa em curso (handoffs, snapshots).
    Pausing,
    /// Pausada, com manifesto.
    Paused,
    /// Retomada em curso.
    Resuming,
    /// Encerramento em curso.
    Ending,
    /// Encerrada.
    Ended,
}

/// Motivo da pausa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    /// `/pause`, `Ctrl-] p`, `octryx pause` ou `pause_run`.
    UserPause,
    /// O processo do lead terminou.
    LeadExited,
    /// Guardrail de orçamento da run.
    Budget,
    /// O daemon caiu; recuperado do log no reinício (pausa não limpa).
    DaemonCrash,
    /// Kill switch.
    StopAll,
}

/// Sessão registrada no manifesto de checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSession {
    /// Função preservada para retomada, sem autorizações temporárias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// Sessão.
    pub session_id: SessionId,
    /// Perfil.
    pub profile: String,
    /// Papel.
    pub role: SessionRole,
    /// Task atendida.
    pub task_id: Option<TaskId>,
    /// Rodada da task no momento da pausa.
    pub round: Option<u32>,
    /// Worktree.
    pub workdir: PathBuf,
    /// Ref de checkpoint do worktree (`refs/octryx/checkpoints/<run>/<task|sessão>/<n>`).
    pub checkpoint_ref: Option<String>,
    /// Id de sessão do harness, para retomada nativa.
    pub native_session_id: Option<String>,
    /// Caminho do handoff escrito pelo agente, quando houve.
    pub handoff: Option<PathBuf>,
    /// Estado da sessão quando a pausa começou.
    pub last_state: SessionState,
}

/// Manifesto de checkpoint (§13), no payload de `runs.<run>.paused` e em
/// `<data_dir>/runs/<run>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointManifest {
    /// Run.
    pub run_id: RunId,
    /// Quando pausou.
    pub paused_at: DateTime<Utc>,
    /// Motivo.
    pub reason: PauseReason,
    /// `false` quando não houve pausa graciosa (queda do daemon, lead morto sem handoff).
    pub clean: bool,
    /// Sessão lead.
    pub lead: ManifestSession,
    /// Workers.
    pub sessions: Vec<ManifestSession>,
    /// Mensagens pendentes no inbox de cada sessão, por id de sessão.
    pub pending_inbox: BTreeMap<String, u32>,
    /// Tempo consumido por task (minutos da rodada e total), para os guardrails retomarem do ponto.
    pub elapsed_minutes: BTreeMap<String, (u32, u32)>,
}

/// Visão de uma run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    /// Run.
    pub run_id: RunId,
    /// Estado.
    pub status: RunStatus,
    /// Sessão lead (a atual, depois de uma retomada).
    pub lead_session_id: SessionId,
    /// Diretório do lead.
    pub workdir: PathBuf,
    /// Sessões vivas da run.
    pub sessions: Vec<SessionId>,
    /// Manifesto, quando pausada.
    pub manifest: Option<CheckpointManifest>,
    /// `true` quando a run foi aberta com `--no-sandbox`.
    #[serde(default)]
    pub lead_no_sandbox: bool,
}

/// Parâmetros de `run.get`, `run.end` e afins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunRef {
    /// Run.
    pub run_id: RunId,
}

/// Parâmetros de `run.end`. O humano usa `run_id`; a tool `end_run` manda o `token` do lead,
/// e a run é a dele (EXEC-009: chamadas de dentro de uma sessão de agente não podem usar `run_id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunEndParams {
    /// Se fornecido, só encerra a mesma pausa revisada pelo operador.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_paused_at: Option<DateTime<Utc>>,
    /// Run (humano).
    #[serde(default)]
    pub run_id: Option<RunId>,
    /// Token do lead (tool `end_run`).
    #[serde(default)]
    pub token: Option<String>,
}

/// Parâmetros de `run.pause`. Pela Control API (humano) usa `run_id`; pela tool
/// `pause_run` o servidor MCP manda o `token` do lead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunPauseParams {
    /// Run (Control API).
    #[serde(default)]
    pub run_id: Option<RunId>,
    /// Token do lead (MCP).
    #[serde(default)]
    pub token: Option<String>,
    /// Motivo.
    pub reason: PauseReason,
}

/// Parâmetros de `run.resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunResumeParams {
    /// Confere o estado revisado pelo operador no momento da transição.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_paused_at: Option<DateTime<Utc>>,
    /// Argumentos transitórios do lead fornecidos pelo humano nesta retomada.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lead_args: Vec<String>,
    /// Run pausada.
    pub run_id: RunId,
    /// Perfil do lead na retomada; pode ser outro harness (sem retomada nativa, só briefing).
    #[serde(default)]
    pub lead_profile: Option<String>,
    /// Ambiente do terminal do usuário (filtrado pelo `env_allow` de cada perfil).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Tamanho do terminal do lead.
    pub cols: u16,
    /// Tamanho do terminal do lead.
    pub rows: u16,
    /// Escolha de `--no-sandbox` na retomada (`None` mantém a escolha da run).
    #[serde(default)]
    pub no_sandbox: Option<bool>,
}

/// Resultado de `run.resume`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunResumeResult {
    /// Run.
    pub run_id: RunId,
    /// Nova sessão do lead (para o launcher fazer `attach`).
    pub lead_session_id: SessionId,
    /// Sessões retomadas.
    pub sessions: Vec<SessionId>,
    /// Divergências encontradas entre os worktrees e os checkpoints (nada é sobrescrito).
    pub divergences: Vec<String>,
}

/// Parâmetros de `agent.handoff_done`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffDoneParams {
    /// Token da sessão.
    pub token: String,
    /// Caminho do handoff escrito (relativo ao worktree).
    pub path: String,
}

/// Tamanho máximo do payload de um frame de `attach`.
pub const ATTACH_MAX_PAYLOAD: usize = 1024 * 1024;

/// Frames binários do `attach`, depois da resposta JSON-RPC de `session.attach`.
///
/// Formato: `[tipo: u8][tamanho: u32 big-endian][payload]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachFrame {
    /// `0x01`, nos dois sentidos: bytes do PTY (servidor → cliente) ou do teclado (cliente → servidor).
    Data(Vec<u8>),
    /// `0x02`, cliente → servidor: novo tamanho do terminal (`cols`, `rows` em u16 BE).
    Resize {
        /// Colunas.
        cols: u16,
        /// Linhas.
        rows: u16,
    },
    /// `0x03`, cliente → servidor: este cliente passa a ter o foco (o PTY assume o tamanho dele).
    Focus,
    /// `0x04`, cliente → servidor: desconectar sem encerrar a sessão.
    Detach,
    /// `0x05`, servidor → cliente: a sessão terminou (código em i32 BE; `i32::MIN` = desconhecido).
    Exit(Option<i32>),
    /// `0x06`, servidor → cliente: mudança de estado da sessão (JSON de [`SessionState`]).
    State(SessionState),
}

/// Erro ao decodificar frames de `attach`.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameError {
    /// Tipo de frame desconhecido.
    #[error("tipo de frame desconhecido: {0:#04x}")]
    UnknownType(u8),
    /// Payload maior que [`ATTACH_MAX_PAYLOAD`].
    #[error("payload de {0} bytes excede o máximo de {ATTACH_MAX_PAYLOAD}")]
    TooLarge(usize),
    /// Payload com tamanho ou conteúdo inválido para o tipo.
    #[error("payload inválido para o frame {kind}: {reason}")]
    InvalidPayload {
        /// Tipo do frame.
        kind: &'static str,
        /// Motivo.
        reason: String,
    },
}

const T_DATA: u8 = 0x01;
const T_RESIZE: u8 = 0x02;
const T_FOCUS: u8 = 0x03;
const T_DETACH: u8 = 0x04;
const T_EXIT: u8 = 0x05;
const T_STATE: u8 = 0x06;

impl AttachFrame {
    /// Codifica o frame.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let (kind, payload): (u8, Vec<u8>) = match self {
            Self::Data(bytes) => (T_DATA, bytes.clone()),
            Self::Resize { cols, rows } => {
                let mut p = cols.to_be_bytes().to_vec();
                p.extend_from_slice(&rows.to_be_bytes());
                (T_RESIZE, p)
            }
            Self::Focus => (T_FOCUS, Vec::new()),
            Self::Detach => (T_DETACH, Vec::new()),
            Self::Exit(code) => (T_EXIT, code.unwrap_or(i32::MIN).to_be_bytes().to_vec()),
            Self::State(state) => (
                T_STATE,
                serde_json::to_vec(state).unwrap_or_else(|_| b"{}".to_vec()),
            ),
        };
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Tenta decodificar um frame do início de `buf`.
    ///
    /// Devolve `Ok(None)` se ainda faltam bytes, ou `Ok(Some((frame, consumidos)))`.
    pub fn decode(buf: &[u8]) -> Result<Option<(Self, usize)>, FrameError> {
        if buf.len() < 5 {
            return Ok(None);
        }
        let kind = buf[0];
        let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
        if len > ATTACH_MAX_PAYLOAD {
            return Err(FrameError::TooLarge(len));
        }
        if buf.len() < 5 + len {
            return Ok(None);
        }
        let payload = &buf[5..5 + len];
        let frame = match kind {
            T_DATA => Self::Data(payload.to_vec()),
            T_RESIZE => {
                if payload.len() != 4 {
                    return Err(FrameError::InvalidPayload {
                        kind: "resize",
                        reason: format!("esperado 4 bytes, recebido {}", payload.len()),
                    });
                }
                Self::Resize {
                    cols: u16::from_be_bytes([payload[0], payload[1]]),
                    rows: u16::from_be_bytes([payload[2], payload[3]]),
                }
            }
            T_FOCUS => Self::Focus,
            T_DETACH => Self::Detach,
            T_EXIT => {
                if payload.len() != 4 {
                    return Err(FrameError::InvalidPayload {
                        kind: "exit",
                        reason: format!("esperado 4 bytes, recebido {}", payload.len()),
                    });
                }
                let code = i32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                Self::Exit((code != i32::MIN).then_some(code))
            }
            T_STATE => Self::State(serde_json::from_slice(payload).map_err(|e| {
                FrameError::InvalidPayload {
                    kind: "state",
                    reason: e.to_string(),
                }
            })?),
            other => return Err(FrameError::UnknownType(other)),
        };
        Ok(Some((frame, 5 + len)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_status_run_id_roundtrips_and_accepts_legacy_json() {
        let legacy = r#"{"sessions":[]}"#;
        let without_run: AgentStatusResult = serde_json::from_str(legacy).unwrap();
        assert_eq!(without_run.run_id, None);
        assert_eq!(serde_json::to_string(&without_run).unwrap(), legacy);

        let with_run: AgentStatusResult =
            serde_json::from_str(r#"{"sessions":[],"run_id":"run-example"}"#).unwrap();
        assert_eq!(with_run.run_id.as_deref(), Some("run-example"));
        let roundtrip: AgentStatusResult =
            serde_json::from_str(&serde_json::to_string(&with_run).unwrap()).unwrap();
        assert_eq!(roundtrip, with_run);
    }

    fn roundtrip(frame: AttachFrame) {
        let bytes = frame.encode();
        let (decoded, used) = AttachFrame::decode(&bytes).unwrap().unwrap();
        assert_eq!(decoded, frame);
        assert_eq!(used, bytes.len());
    }

    #[test]
    fn tool_catalog_respects_roles() {
        let lead = tools_for_role(SessionRole::Lead);
        let worker = tools_for_role(SessionRole::Worker);
        assert!(lead.contains(&tools::SPAWN_AGENT) && lead.contains(&tools::CREATE_TASK));
        assert!(lead.contains(&tools::UPDATE_TASK_BASE));
        assert!(lead.contains(&tools::GITHUB) && !worker.contains(&tools::GITHUB));
        assert!(!worker.contains(&tools::SPAWN_AGENT) && !worker.contains(&tools::CREATE_TASK));
        assert!(!worker.contains(&tools::UPDATE_TASK_BASE));
        assert!(worker.contains(&tools::ASK) && worker.contains(&tools::WAIT_FOR_EVENTS));
        assert!(worker.contains(&tools::SUBMIT) && !lead.contains(&tools::SUBMIT));
        assert!(lead.contains(&tools::PAUSE_RUN) && !worker.contains(&tools::PAUSE_RUN));
        assert!(worker.contains(&tools::HANDOFF_DONE) && lead.contains(&tools::HANDOFF_DONE));
        assert!(lead.contains(&tools::GET_PLAYBOOK) && !worker.contains(&tools::GET_PLAYBOOK));
        assert!(tools_for_role(SessionRole::Reviewer).is_empty());
    }

    #[test]
    fn frames_roundtrip() {
        roundtrip(AttachFrame::Data(b"ola\x1b[0m".to_vec()));
        roundtrip(AttachFrame::Data(Vec::new()));
        roundtrip(AttachFrame::Resize {
            cols: 120,
            rows: 40,
        });
        roundtrip(AttachFrame::Focus);
        roundtrip(AttachFrame::Detach);
        roundtrip(AttachFrame::Exit(Some(0)));
        roundtrip(AttachFrame::Exit(Some(-9)));
        roundtrip(AttachFrame::Exit(None));
        roundtrip(AttachFrame::State(SessionState::NeedsAttention));
        roundtrip(AttachFrame::State(SessionState::Exited { code: Some(1) }));
    }

    #[test]
    fn decode_waits_for_complete_frame_and_handles_concatenation() {
        let mut bytes = AttachFrame::Data(b"abc".to_vec()).encode();
        assert_eq!(AttachFrame::decode(&bytes[..3]).unwrap(), None);
        assert_eq!(AttachFrame::decode(&bytes[..6]).unwrap(), None);
        bytes.extend(AttachFrame::Focus.encode());
        let (first, used) = AttachFrame::decode(&bytes).unwrap().unwrap();
        assert_eq!(first, AttachFrame::Data(b"abc".to_vec()));
        let (second, _) = AttachFrame::decode(&bytes[used..]).unwrap().unwrap();
        assert_eq!(second, AttachFrame::Focus);
    }

    #[test]
    fn decode_rejects_bad_frames() {
        assert_eq!(
            AttachFrame::decode(&[0x7f, 0, 0, 0, 0]),
            Err(FrameError::UnknownType(0x7f))
        );
        let huge = u32::try_from(ATTACH_MAX_PAYLOAD + 1).unwrap().to_be_bytes();
        assert!(matches!(
            AttachFrame::decode(&[T_DATA, huge[0], huge[1], huge[2], huge[3]]),
            Err(FrameError::TooLarge(_))
        ));
        assert!(matches!(
            AttachFrame::decode(&[T_RESIZE, 0, 0, 0, 1, 9]),
            Err(FrameError::InvalidPayload { .. })
        ));
    }

    #[test]
    fn spawn_params_reject_unknown_fields_and_default_optionals() {
        let ok: SessionSpawnParams = serde_json::from_value(serde_json::json!({
            "profile": "claude", "role": "lead", "workdir": "/w", "cols": 120, "rows": 40
        }))
        .unwrap();
        assert!(ok.env.is_empty() && ok.session_id.is_none() && ok.extra_args.is_empty());
        assert!(!ok.no_sandbox);
        let with_no_sb: SessionSpawnParams = serde_json::from_value(serde_json::json!({
            "profile": "claude", "role": "lead", "workdir": "/w", "cols": 120, "rows": 40,
            "no_sandbox": true
        }))
        .unwrap();
        assert!(with_no_sb.no_sandbox);
        assert_eq!(
            serde_json::to_value(SessionSandboxKind::Harness).unwrap(),
            serde_json::json!("harness")
        );
        let bad = serde_json::from_value::<SessionSpawnParams>(serde_json::json!({
            "profile": "claude", "role": "lead", "workdir": "/w", "cols": 1, "rows": 1, "x": 1
        }));
        assert!(bad.is_err());
    }
}

// --- EXEC-009: segurança da Control API, fila de aprovação e guarda de git ---

/// Lista os pedidos de aprovação pendentes (humano).
pub const METHOD_APPROVAL_LIST: &str = "approval.list";
/// Decide um pedido de aprovação (humano).
pub const METHOD_APPROVAL_DECIDE: &str = "approval.decide";
/// Lista worktrees gerenciados e informa quais podem ser removidos com segurança (leitura).
pub const METHOD_CLEAN_LIST: &str = "clean.list";
/// Remove apenas os worktrees gerenciados liberados, com revalidação imediata (humano).
pub const METHOD_CLEAN_APPLY: &str = "clean.apply";

/// Parâmetros de `clean.apply`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanApplyParams {
    /// Lista opcional dos nomes liberados exibidos antes da confirmação.
    /// Quando informada, só esses nomes são considerados (e ainda revalidados).
    #[serde(default)]
    pub candidates: Option<Vec<String>>,
}

/// Diagnóstico de uma entrada em `<data_dir>/worktrees`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanWorktreeEntry {
    /// Nome da entrada dentro de `<data_dir>/worktrees`.
    pub name: String,
    /// Caminho completo da entrada.
    pub path: PathBuf,
    /// Tamanho alocado em disco (bytes), sem seguir links simbólicos.
    pub size_bytes: u64,
    /// Raiz do repositório git associado, quando identificada.
    pub repo: Option<PathBuf>,
    /// Branch atual do worktree, quando identificada.
    pub branch: Option<String>,
    /// Sessão mais recente associada ao worktree, quando houver.
    pub session_id: Option<SessionId>,
    /// Se alguma sessão associada ainda está ativa.
    pub session_active: bool,
    /// Run mais recente associada ao worktree, quando houver.
    pub run_id: Option<RunId>,
    /// Estado da run associada, quando houver.
    pub run_status: Option<RunStatus>,
    /// Task mais recente associada ao worktree, quando houver.
    pub task_id: Option<TaskId>,
    /// Estado da task associada (ex.: `APPROVED`, `IN_PROGRESS`), quando existir.
    pub task_status: Option<String>,
    /// Se a pasta é um worktree registrado do git.
    pub git_registered: bool,
    /// Se o worktree cumpre todos os critérios para remoção segura.
    pub removable: bool,
    /// Motivos que impedem a remoção (vazio quando `removable == true`).
    #[serde(default)]
    pub reasons: Vec<String>,
}

/// Resumo de uso de disco de uma categoria em `<data_dir>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskUsageCategory {
    /// Nome da categoria (`worktrees`, `sessions`, `database`, `boards`, `runs`, `sandbox`, `other`).
    pub category: String,
    /// Tamanho alocado em disco (bytes), sem seguir links simbólicos.
    pub bytes: u64,
    /// Quantidade de itens contabilizados na categoria.
    pub items: usize,
    /// Espaço estimado liberável com segurança (bytes).
    #[serde(default)]
    pub removable_bytes: u64,
}

/// Resultado de `clean.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanListResult {
    /// Diretório inspecionado (`<data_dir>/worktrees`).
    pub worktrees_dir: PathBuf,
    /// Soma do tamanho de todas as entradas listadas.
    pub total_bytes: u64,
    /// Soma do tamanho das entradas liberadas para remoção.
    pub removable_bytes: u64,
    /// Entradas encontradas, em ordem alfabética por `name`.
    pub entries: Vec<CleanWorktreeEntry>,
    /// Avisos gerais da varredura (ex.: raiz de worktrees é symlink).
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Tamanho total alocado em `<data_dir>` (bytes), sem seguir links simbólicos.
    #[serde(default)]
    pub data_dir_total_bytes: u64,
    /// Uso de disco quebrado por categoria em `<data_dir>`.
    #[serde(default)]
    pub categories: Vec<DiskUsageCategory>,
}

/// Registro de um worktree removido por `clean.apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanRemovedEntry {
    /// Nome da pasta removida.
    pub name: String,
    /// Caminho removido.
    pub path: PathBuf,
    /// Repositório git do qual o worktree foi desregistrado.
    pub repo: PathBuf,
    /// Branch mantida intacta.
    pub branch: Option<String>,
    /// Sessão associada, quando houver.
    pub session_id: Option<SessionId>,
    /// Run associada, quando houver.
    pub run_id: Option<RunId>,
    /// Tamanho estimado liberado (bytes).
    pub size_bytes: u64,
}

/// Resultado de `clean.apply`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanApplyResult {
    /// Worktrees efetivamente removidos.
    pub removed: Vec<CleanRemovedEntry>,
    /// Worktrees mantidos (incluindo os que mudaram entre a lista e a remoção).
    pub kept: Vec<CleanWorktreeEntry>,
    /// Total estimado liberado (bytes).
    pub freed_bytes: u64,
    /// Avisos gerais da execução.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Payload do evento `runs.<run>.worktree_removed` (ou `worktrees.<nome>.worktree_removed` sem run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRemovedPayload {
    pub name: String,
    pub path: PathBuf,
    pub repo: PathBuf,
    pub branch: Option<String>,
    pub session_id: Option<SessionId>,
    pub run_id: Option<RunId>,
    pub task_id: Option<TaskId>,
    pub size_bytes: u64,
}

/// Variável de ambiente dos workers em worktree gerenciado: a única ref de branch que o
/// hook `reference-transaction` deixa o worker atualizar (ex.: `refs/heads/octryx/<sessão>`).
pub const ENV_ALLOWED_REF: &str = "OCTRYX_ALLOWED_REF";

/// Classe de um método da Control API, para a checagem do processo que chama (D30).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MethodClass {
    /// Sem restrição (`system.ping`).
    Public,
    /// Exige token de sessão; a identidade vem do token.
    Agent,
    /// Só leitura do humano; permitido também de dentro de sessões de agente.
    HumanRead,
    /// Ação do humano; recusada quando quem chama está dentro da árvore de processos de uma sessão.
    HumanAction,
}

/// Pedido de aprovação humana aberto por uma decisão `ask` da política (D26).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Identificador do pedido (sem ponto, D-ids).
    pub approval_id: String,
    /// Sessão que quer executar.
    pub session_id: SessionId,
    /// Papel da sessão.
    pub role: SessionRole,
    /// Task da sessão, quando houver.
    pub task_id: Option<TaskId>,
    /// Ferramenta do harness (ex.: `Bash`).
    pub tool: String,
    /// Resumo curto do comando (dado não confiável, truncado, usado em notificações).
    pub summary: String,
    /// Comando inteiro (dado não confiável), com segredos mascarados e caracteres de controle
    /// visíveis (`\n`, `\x1b`), limitado a 16 KiB.
    #[serde(default)]
    pub command: String,
    /// `true` quando o comando excedeu 16 KiB e foi cortado; só pode ser negado.
    #[serde(default)]
    pub command_truncated: bool,
    /// Pasta de trabalho onde o comando seria executado.
    #[serde(default)]
    pub workdir: String,
    /// Regra da política que pediu aprovação.
    pub rule: Option<String>,
    /// Alvos resolvidos pelo analisador de comandos destrutivos (até 5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    /// Quando foi aberto.
    pub requested_at: DateTime<Utc>,
    /// Quando o hook deixa de esperar (o pedido permanece aberto aguardando decisão).
    pub expires_at: DateTime<Utc>,
    /// `true` após o prazo do hook vencer, indicando que o agente aguarda decisão humana.
    #[serde(default)]
    pub waiting_decision: bool,
}

/// Resultado de `approval.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalListResult {
    /// Pedidos pendentes, do mais antigo para o mais novo.
    pub pending: Vec<ApprovalRequest>,
}

/// Parâmetros de `approval.decide`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalDecideParams {
    /// Confere o estado revisado pelo operador no momento da transição.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_late: Option<bool>,
    /// Pedido.
    pub approval_id: String,
    /// `true` aprova, `false` nega.
    pub approve: bool,
    /// Observação do humano, repassada ao agente na negação.
    #[serde(default)]
    pub note: Option<String>,
}

/// Payload de `approvals.<id>.decided` e `approvals.<id>.expired`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalOutcome {
    /// Pedido.
    pub approval_id: String,
    /// Aprovado?
    pub approved: bool,
    /// Observação do humano.
    pub note: Option<String>,
    /// `human` ou `timeout`.
    pub decided_by: String,
}

#[cfg(test)]
mod signal_result_compat_tests {
    use super::TaskSignalResult;

    #[test]
    fn resultado_antigo_continua_legivel() {
        let antigo = serde_json::json!({"task_id":"T-COMPAT", "status":"IN_PROGRESS", "round":1});
        let result: TaskSignalResult = serde_json::from_value(antigo).unwrap();
        assert!(!result.already_received);
        assert!(
            serde_json::to_value(result)
                .unwrap()
                .get("already_received")
                .is_none()
        );
    }

    #[test]
    fn clean_list_result_aceita_json_legado_e_categorias() {
        let legado = serde_json::json!({
            "worktrees_dir": "/tmp/data/worktrees",
            "total_bytes": 1024,
            "removable_bytes": 512,
            "entries": [],
        });
        let decoded: super::CleanListResult = serde_json::from_value(legado).unwrap();
        assert_eq!(decoded.data_dir_total_bytes, 0);
        assert!(decoded.categories.is_empty());
        assert!(decoded.warnings.is_empty());

        let com_categorias = super::CleanListResult {
            worktrees_dir: std::path::PathBuf::from("/tmp/data/worktrees"),
            total_bytes: 1024,
            removable_bytes: 512,
            entries: Vec::new(),
            warnings: vec!["aviso".to_string()],
            data_dir_total_bytes: 4096,
            categories: vec![super::DiskUsageCategory {
                category: "worktrees".to_string(),
                bytes: 1024,
                items: 1,
                removable_bytes: 512,
            }],
        };
        let encoded = serde_json::to_value(&com_categorias).unwrap();
        let roundtrip: super::CleanListResult = serde_json::from_value(encoded).unwrap();
        assert_eq!(roundtrip, com_categorias);
    }
}

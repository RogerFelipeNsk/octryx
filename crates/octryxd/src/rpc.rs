//! Control API JSON-RPC 2.0 sobre Unix socket com framing NDJSON (E12).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use octryx_core::api::{
    AgentGithubParams, AgentReviewParams, AgentSpawnParams, AgentStatusParams,
    AgentTaskCreateParams, AgentTaskUpdateBaseParams, ApprovalDecideParams, AttachFrame,
    CleanApplyParams, ERR_FORBIDDEN, EventsWaitParams, GithubEnableParams, HandoffDoneParams,
    HookReportParams, InboxAckParams, InboxReadParams, METHOD_AGENT_FLOW, METHOD_AGENT_GITHUB,
    METHOD_AGENT_HANDOFF_DONE, METHOD_AGENT_PLAYBOOK, METHOD_AGENT_REVIEW, METHOD_AGENT_SPAWN,
    METHOD_AGENT_STATUS, METHOD_AGENT_TASK_CREATE, METHOD_AGENT_TASK_UPDATE_BASE,
    METHOD_AGENT_WHOAMI, METHOD_APPROVAL_DECIDE, METHOD_APPROVAL_LIST, METHOD_CLEAN_APPLY,
    METHOD_CLEAN_LIST, METHOD_EVENTS_WAIT, METHOD_GITHUB_ENABLE, METHOD_HOOK_REPORT,
    METHOD_INBOX_ACK, METHOD_INBOX_READ, METHOD_MSG_REPLY, METHOD_MSG_SEND, METHOD_RUN_END,
    METHOD_RUN_GET, METHOD_RUN_LIST, METHOD_RUN_PAUSE, METHOD_RUN_RESUME, METHOD_SESSION_ATTACH,
    METHOD_SESSION_GET, METHOD_SESSION_KILL, METHOD_SESSION_LIST, METHOD_SESSION_SPAWN,
    METHOD_SYSTEM_STOP_ALL, METHOD_SYSTEM_STOP_IDLE, METHOD_TASK_RESUME, METHOD_TASK_SIGNAL,
    MsgReplyParams, MsgSendParams, RunEndParams, RunPauseParams, RunRef, RunResumeParams,
    SessionAttachParams, SessionKillParams, SessionListParams, SessionRef, SessionSpawnParams,
    SystemPingResult, TaskResumeParams, TaskSignalParams, TokenParams,
};
use octryx_core::{Participant, SessionState, SubjectFilter, Task, TaskId};
use octryx_pty::AttachHandle;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;

use crate::security::{
    ConfinementProbe, check_caller_access, confinement_denies, effective_method_class, is_same_uid,
    read_peer_identity, resolve_caller_session,
};
use crate::service::CoreService;
use crate::sessions::{METHOD_SESSION_METRICS, SessionService};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyParams {
    run_id: octryx_core::RunId,
    #[serde(default)]
    diferencas_esperadas: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RpcRequest {
    jsonrpc: String,
    #[serde(default)]
    id: Value,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct RpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
struct RpcError {
    code: i64,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

#[derive(Debug, Serialize)]
struct RpcNotification {
    jsonrpc: &'static str,
    method: &'static str,
    params: Value,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTaskParams {
    #[serde(deserialize_with = "Task::deserialize_request")]
    task: Task,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeliveryRef {
    run_id: octryx_core::RunId,
    delivery_id: octryx_core::DeliveryId,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignTaskParams {
    task_id: TaskId,
    assignee: Participant,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelTaskParams {
    task_id: TaskId,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetTaskParams {
    task_id: TaskId,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsListParams {
    #[serde(default = "default_all_filter")]
    filter: SubjectFilter,
    #[serde(default)]
    from_seq: Option<u64>,
    #[serde(default = "default_list_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventsSubscribeParams {
    #[serde(default = "default_all_filter")]
    filter: SubjectFilter,
    #[serde(default)]
    from_seq: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct RunListParams {
    #[serde(default, alias = "all")]
    include_ended: Option<bool>,
}

fn default_all_filter() -> SubjectFilter {
    SubjectFilter::parse(">").expect("'>' é filtro válido")
}

const fn default_list_limit() -> usize {
    100
}

/// Contexto compartilhado pelos handlers da Control API.
#[derive(Clone)]
pub struct ControlContext {
    pub(crate) admission: Arc<tokio::sync::RwLock<bool>>,
    pub(crate) stop_idle: watch::Sender<bool>,
    pub service: CoreService,
    pub sessions: SessionService,
    pub started_at: Instant,
    pub data_dir: Arc<PathBuf>,
    pub exe_path: Option<PathBuf>,
    pub exe_id: Option<String>,
    /// Sonda da marca de sandbox do kernel (D52).
    pub probe: Arc<dyn ConfinementProbe>,
    /// O daemon está confinado: a marca não distingue ninguém e vale só a árvore de processos.
    pub daemon_confined: bool,
}

#[cfg(unix)]
fn process_cpu_time_us() -> Option<u64> {
    use nix::sys::resource::{UsageWho, getrusage};
    use nix::sys::time::TimeVal;

    fn timeval_to_us(tv: TimeVal) -> Option<u64> {
        let secs = u64::try_from(tv.tv_sec()).ok()?;
        let usec = u64::try_from(tv.tv_usec()).ok()?;
        secs.checked_mul(1_000_000)?.checked_add(usec)
    }

    let usage = getrusage(UsageWho::RUSAGE_SELF).ok()?;
    timeval_to_us(usage.user_time())?.checked_add(timeval_to_us(usage.system_time())?)
}

#[cfg(not(unix))]
fn process_cpu_time_us() -> Option<u64> {
    None
}

fn ok_response(id: Value, result: Value) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0",
        id,
        result: Some(result),
        error: None,
    }
}

fn err_response(
    id: Value,
    code: i64,
    message: impl Into<String>,
    data: Option<Value>,
) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0",
        id,
        result: None,
        error: Some(RpcError {
            code,
            message: message.into(),
            data,
        }),
    }
}

async fn write_ndjson_line<T: Serialize>(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    msg: &T,
) -> std::io::Result<()> {
    let mut line = serde_json::to_string(msg).map_err(std::io::Error::other)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await
}

fn parse_params<T: for<'de> Deserialize<'de>>(raw: Value) -> Result<T, (i64, String)> {
    let normalized = if raw.is_null() {
        serde_json::json!({})
    } else {
        raw
    };
    serde_json::from_value(normalized)
        .map_err(|err| (-32602, format!("parâmetros inválidos: {err}")))
}

/// Atende uma conexão Unix socket com framing NDJSON até EOF ou shutdown do daemon.
pub async fn handle_connection(
    stream: UnixStream,
    ctx: ControlContext,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let peer = match read_peer_identity(&stream) {
        Ok(peer) => peer,
        Err(err) => {
            tracing::warn!(error = %err, "conexão recusada: falha ao identificar peer do socket");
            return;
        }
    };
    if !is_same_uid(peer.uid) {
        tracing::warn!(
            peer_uid = peer.uid,
            peer_pid = peer.pid,
            "conexão recusada: UID do cliente difere do UID do daemon"
        );
        return;
    }

    let caller_session = resolve_caller_session(peer.pid, &ctx.sessions.live_session_pids()).await;
    // Marca do kernel calculada junto da identidade; é herdada e não some com `setsid`.
    let confined_at_accept = ctx.probe.is_confined(peer.pid);

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line_buf = String::new();

    loop {
        line_buf.clear();
        let line_opt = tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            res = reader.read_line(&mut line_buf) => {
                match res {
                    Ok(0) => None,
                    Ok(_) => Some(line_buf.trim_end_matches(&['\r', '\n'][..]).to_string()),
                    Err(err) => {
                        tracing::debug!(error = %err, "erro lendo linha NDJSON no socket");
                        None
                    }
                }
            }
        };

        let Some(line) = line_opt else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }

        let req: RpcRequest = match serde_json::from_str(&line) {
            Ok(req) => req,
            Err(err) => {
                let resp = err_response(Value::Null, -32700, format!("JSON inválido: {err}"), None);
                let _ = write_ndjson_line(&mut write_half, &resp).await;
                continue;
            }
        };

        if req.jsonrpc != "2.0" {
            let resp = err_response(req.id, -32600, "campo 'jsonrpc' deve ser '2.0'", None);
            if write_ndjson_line(&mut write_half, &resp).await.is_err() {
                break;
            }
            continue;
        }

        if !ctx.sessions.project_peer_allowed(
            caller_session.as_ref(),
            &req.method,
            &req.params,
            confined_at_accept && !ctx.daemon_confined,
        ) {
            let resp = err_response(
                req.id,
                ERR_FORBIDDEN,
                "chamador fora da sessão ou do projeto autorizado",
                None,
            );
            if write_ndjson_line(&mut write_half, &resp).await.is_err() {
                break;
            }
            continue;
        }
        if let Some(ref sid) = caller_session
            && check_caller_access(Some(sid), &req.method, &req.params).is_err()
        {
            ctx.sessions
                .record_security_forbidden(sid, &req.method, peer.pid)
                .await;
            let resp = err_response(
                req.id,
                ERR_FORBIDDEN,
                format!(
                    "método '{}' exige ação humana e não é permitido de dentro de uma sessão de agente",
                    req.method
                ),
                None,
            );
            if write_ndjson_line(&mut write_half, &resp).await.is_err() {
                break;
            }
            continue;
        }

        // Sem sessão resolvida, "humano" exige processo vivo e fora de qualquer sandbox (D52).
        // Reavalia na hora da chamada: o peer pode ter morrido deixando o descritor com um filho.
        if caller_session.is_none()
            && confinement_denies(
                effective_method_class(&req.method, &req.params),
                None,
                ctx.probe.as_ref(),
                ctx.daemon_confined,
                peer.pid,
                confined_at_accept,
            )
        {
            tracing::warn!(
                method = %req.method,
                peer_pid = peer.pid,
                "ação humana negada: chamador confinado por sandbox ou já encerrado"
            );
            let resp = err_response(
                req.id,
                ERR_FORBIDDEN,
                format!(
                    "método '{}' exige ação humana: rode num terminal fora do sandbox (o chamador está confinado ou já encerrou)",
                    req.method
                ),
                None,
            );
            if write_ndjson_line(&mut write_half, &resp).await.is_err() {
                break;
            }
            continue;
        }

        if req.method == METHOD_SESSION_ATTACH {
            let params: SessionAttachParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => {
                    let resp = err_response(req.id, code, msg, None);
                    let _ = write_ndjson_line(&mut write_half, &resp).await;
                    continue;
                }
            };

            let (info, handle, state_rx) = match ctx
                .sessions
                .attach(&params.session_id, (params.cols, params.rows))
            {
                Ok(res) => res,
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    let resp = err_response(req.id, code, msg, data);
                    let _ = write_ndjson_line(&mut write_half, &resp).await;
                    continue;
                }
            };

            let info_val = match serde_json::to_value(&info) {
                Ok(v) => v,
                Err(err) => {
                    let resp = err_response(req.id, -32603, err.to_string(), None);
                    let _ = write_ndjson_line(&mut write_half, &resp).await;
                    continue;
                }
            };
            let ack = ok_response(req.id, info_val);
            if write_ndjson_line(&mut write_half, &ack).await.is_err() {
                return;
            }

            let pending_bytes = reader.buffer().to_vec();
            let read_half = reader.into_inner();
            run_attach_session(
                read_half,
                write_half,
                pending_bytes,
                info.state,
                handle,
                state_rx,
                shutdown_rx,
                ctx.sessions.clone(),
                params.session_id,
            )
            .await;
            return;
        }

        if req.method == "events.subscribe" {
            let params: EventsSubscribeParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => {
                    let resp = err_response(req.id, code, msg, None);
                    let _ = write_ndjson_line(&mut write_half, &resp).await;
                    continue;
                }
            };

            let mut sub = match ctx
                .service
                .subscribe_events(params.filter, params.from_seq)
                .await
            {
                Ok(s) => s,
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    let resp = err_response(req.id, code, msg, data);
                    let _ = write_ndjson_line(&mut write_half, &resp).await;
                    continue;
                }
            };

            let ack = ok_response(req.id, serde_json::json!({ "subscribed": true }));
            if write_ndjson_line(&mut write_half, &ack).await.is_err() {
                break;
            }

            // Stream de notificações até o cliente fechar a conexão ou o daemon encerrar.
            let mut sub_line = String::new();
            loop {
                sub_line.clear();
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            return;
                        }
                    }
                    eof = reader.read_line(&mut sub_line) => {
                        if matches!(eof, Ok(0) | Err(_)) {
                            return;
                        }
                    }
                    item = sub.next() => {
                        match item {
                            Some(Ok(seq_ev)) => {
                                let notif = RpcNotification {
                                    jsonrpc: "2.0",
                                    method: "events.event",
                                    params: serde_json::json!({ "event": seq_ev.event }),
                                };
                                if write_ndjson_line(&mut write_half, &notif).await.is_err() {
                                    return;
                                }
                            }
                            Some(Err(err)) => {
                                tracing::warn!(error = %err, "erro no stream de events.subscribe");
                                return;
                            }
                            None => return,
                        }
                    }
                }
            }
        }

        let stage = match req.method.as_str() {
            METHOD_HOOK_REPORT => "hook_enter",
            METHOD_EVENTS_WAIT => "events_wait",
            _ => "agent_rpc",
        };
        let trace = req
            .params
            .get("token")
            .and_then(Value::as_str)
            .and_then(|t| ctx.sessions.trace_call(t));
        let dispatch = dispatch_unary(&ctx, req);
        let resp = match &trace {
            Some(call) => call.run(stage, dispatch).await,
            None => dispatch.await,
        };
        let sent = write_ndjson_line(&mut write_half, &resp).await;
        if let Some(call) = trace {
            call.sent(sent.is_ok()).await;
        }
        if sent.is_err() {
            break;
        }
    }
}

async fn dispatch_unary(ctx: &ControlContext, req: RpcRequest) -> RpcResponse {
    let id = req.id;
    // Uma atualização nunca espera atrás de uma RPC que possa iniciar trabalho.
    // Após fechar a admissão, nenhuma conexão já aceita pode criar uma sessão.
    if req.method == METHOD_SYSTEM_STOP_IDLE {
        let Ok(mut closed) = ctx.admission.try_write() else {
            return ok_response(id, serde_json::json!({"stopping":false}));
        };
        let idle = !*closed && ctx.sessions.idle_for_update();
        if idle {
            *closed = true;
            ctx.stop_idle.send_replace(true);
        }
        return ok_response(id, serde_json::json!({"stopping":idle}));
    }
    let closed = ctx.admission.read().await;
    if *closed {
        return err_response(id, -32603, "daemon encerrando para atualização", None);
    }
    match req.method.as_str() {
        "system.ping" => {
            let uptime_ms = u64::try_from(ctx.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            let result = SystemPingResult {
                version: env!("CARGO_PKG_VERSION").to_string(),
                uptime_ms,
                data_dir: ctx.data_dir.as_ref().clone(),
                pid: std::process::id(),
                exe_path: ctx.exe_path.clone(),
                exe_id: ctx.exe_id.clone(),
                cpu_time_us: process_cpu_time_us(),
            };
            ok_response(
                id,
                serde_json::to_value(result).expect("SystemPingResult deve serializar"),
            )
        }
        "task.create" => {
            let params: CreateTaskParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            match ctx.service.create_task(params.task).await {
                Ok((task_id, seq)) => {
                    ok_response(id, serde_json::json!({ "task_id": task_id, "seq": seq }))
                }
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "task.assign" => {
            let params: AssignTaskParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            let _guard = ctx.sessions.inner.task_spawn_lock.lock().await;
            if let Ok(state) = ctx.service.get_task(&params.task_id).await
                && let Some(task) = state.contract
            {
                if task.delivery.is_some() {
                    return err_response(
                        id,
                        -32002,
                        "plano exige worker em worktree gerenciada",
                        None,
                    );
                }
                match ctx.sessions.delivery_wait(&task).await {
                    Ok(Some(reason)) => return err_response(id, -32002, reason, None),
                    Err(e) => return err_response(id, -32002, e.to_string(), None),
                    Ok(None) => (),
                }
            }
            match ctx
                .service
                .assign_task(params.task_id, params.assignee)
                .await
            {
                Ok((revision, seq)) => {
                    ok_response(id, serde_json::json!({ "revision": revision, "seq": seq }))
                }
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "task.cancel" => {
            let params: CancelTaskParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            match ctx
                .service
                .cancel_task(params.task_id.clone(), params.reason)
                .await
            {
                Ok((revision, seq)) => {
                    ctx.sessions.clear_reviewer_wait(&params.task_id);
                    ok_response(id, serde_json::json!({ "revision": revision, "seq": seq }))
                }
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_TASK_RESUME => {
            let params: TaskResumeParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            match ctx
                .sessions
                .resume_review_if_possible(&ctx.service, &params.task_id, params.reason.clone())
                .await
            {
                Ok(Some((revision, seq))) => {
                    return ok_response(
                        id,
                        serde_json::json!({ "revision": revision, "seq": seq }),
                    );
                }
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    return err_response(id, code, msg, data);
                }
                Ok(None) => {}
            }
            match ctx
                .service
                .resume_task(params.task_id.clone(), params.reason.clone())
                .await
            {
                Ok((revision, seq)) => {
                    if let Ok(state) = ctx.service.get_task(&params.task_id).await
                        && let Err(err) = ctx
                            .sessions
                            .notify_task_resumed(
                                &params.task_id,
                                state.run_id.as_ref(),
                                params.reason.as_deref(),
                            )
                            .await
                    {
                        tracing::warn!(task = %params.task_id, error = %err, "falha ao enviar instrução runtime de task.resume");
                    }
                    ok_response(id, serde_json::json!({ "revision": revision, "seq": seq }))
                }
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "task.get" => {
            let params: GetTaskParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            match ctx.service.get_task(&params.task_id).await {
                Ok(state) => match serde_json::to_value(state) {
                    Ok(v) => ok_response(id, v),
                    Err(err) => err_response(id, -32603, err.to_string(), None),
                },
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "delivery.get" => {
            let params: DeliveryRef = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            match ctx
                .sessions
                .delivery_report(&ctx.service, &params.run_id, Some(&params.delivery_id))
                .await
            {
                Ok(data) => ok_response(id, data),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "run.inspect" | "run.progress" | "run.delivery" => {
            let params: RunRef = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            let result = if req.method == "run.delivery" {
                ctx.sessions
                    .delivery_report(&ctx.service, &params.run_id, None)
                    .await
            } else if req.method == "run.progress" {
                ctx.sessions.progress_report(&params.run_id).await
            } else {
                ctx.sessions.inspect_run(&ctx.service, &params.run_id).await
            };
            match result {
                Ok(data) => ok_response(id, data),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "doctor.permissions" => match ctx.service.permission_report().await {
            Ok(report) => ok_response(id, report),
            Err(err) => {
                let (code, msg, data) = err.to_rpc();
                err_response(id, code, msg, data)
            }
        },
        "events.list" => {
            let params: EventsListParams = match parse_params(req.params) {
                Ok(p) => p,
                Err((code, msg)) => return err_response(id, code, msg, None),
            };
            match ctx
                .service
                .list_events(&params.filter, params.from_seq, params.limit)
                .await
            {
                Ok(events) => match serde_json::to_value(events) {
                    Ok(v) => ok_response(id, v),
                    Err(err) => err_response(id, -32603, err.to_string(), None),
                },
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        other => {
            if let Some(resp) = dispatch_session_unary(ctx, id.clone(), other, req.params).await {
                resp
            } else {
                err_response(id, -32601, format!("método desconhecido: '{other}'"), None)
            }
        }
    }
}

async fn dispatch_session_unary(
    ctx: &ControlContext,
    id: Value,
    method: &str,
    raw_params: Value,
) -> Option<RpcResponse> {
    let resp = match method {
        METHOD_SESSION_SPAWN => {
            let params: SessionSpawnParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.spawn(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_SESSION_LIST => {
            let params: SessionListParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.list(params.include_exited).await {
                Ok(list) => serialize_ok(id, &list),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_SESSION_GET => {
            let params: SessionRef = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.get(&params.session_id).await {
                Ok(info) => serialize_ok(id, &info),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "session.usage" => {
            let params: crate::usage::Report = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.report_usage(params).await {
                Ok(v) => serialize_ok(id, &v),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_SESSION_METRICS => {
            let params: SessionRef = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.metrics(&params.session_id).await {
                Ok(metrics) => serialize_ok(id, &metrics),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_SESSION_KILL => {
            let params: SessionKillParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.kill(&params.session_id, params.grace_ms).await {
                Ok(info) => serialize_ok(id, &info),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_HOOK_REPORT => {
            let params: HookReportParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.report_hook_params(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_WHOAMI => {
            let params: TokenParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.whoami(params) {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_MSG_SEND => {
            let params: MsgSendParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.msg_send(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_MSG_REPLY => {
            let params: MsgReplyParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.msg_reply(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_INBOX_READ => {
            let params: InboxReadParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.inbox_read(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_INBOX_ACK => {
            let params: InboxAckParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.inbox_ack(params).await {
                Ok(res) => ok_response(id, res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_EVENTS_WAIT => {
            let params: EventsWaitParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.events_wait(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_TASK_CREATE => {
            let params: AgentTaskCreateParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.agent_task_create(params).await {
                Ok(res) => ok_response(id, res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_TASK_UPDATE_BASE => {
            let params: AgentTaskUpdateBaseParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.agent_task_update_base(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_SPAWN => {
            let params: AgentSpawnParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.agent_spawn(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_FLOW => {
            let params: octryx_core::api::AgentFlowParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx
                .sessions
                .audit_tool(
                    &params.token,
                    "flow",
                    &params.action,
                    ctx.sessions.agent_flow(params.clone()),
                )
                .await
            {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_GITHUB => {
            let params: AgentGithubParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx
                .sessions
                .audit_tool(
                    &params.token,
                    "github",
                    &params.action,
                    ctx.sessions.agent_github(params.clone()),
                )
                .await
            {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_REVIEW => {
            let params: AgentReviewParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.agent_review(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_STATUS => {
            let params: AgentStatusParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.status_with_summary(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_PLAYBOOK => {
            let params: TokenParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.agent_playbook(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_TASK_SIGNAL => {
            let params: TaskSignalParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.task_signal(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_AGENT_HANDOFF_DONE => {
            let params: HandoffDoneParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.handoff_done(params).await {
                Ok(res) => ok_response(id, res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        "policy.show" | "policy.apply" => {
            let params: PolicyParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx
                .sessions
                .policy_config(
                    &params.run_id,
                    method == "policy.apply",
                    params.diferencas_esperadas.as_ref(),
                )
                .await
            {
                Ok(res) => ok_response(id, res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_RUN_LIST => {
            let params: RunListParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            let include_ended = params.include_ended.unwrap_or(true);
            match ctx.sessions.run_list(include_ended).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_RUN_GET => {
            let params: RunRef = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.run_get(&params.run_id).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_RUN_PAUSE => {
            let params: RunPauseParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.pause_run(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_RUN_RESUME => {
            let params: RunResumeParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.resume_run(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_RUN_END => {
            let params: RunEndParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.end_run_with_params(params).await {
                Ok(res) => ok_response(id, res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_APPROVAL_LIST => {
            let _: serde_json::Map<String, Value> = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.approval_list().await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_GITHUB_ENABLE => {
            let params: GithubEnableParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.github_enable(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_APPROVAL_DECIDE => {
            let params: ApprovalDecideParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.approval_decide(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_CLEAN_LIST => {
            let _: serde_json::Map<String, Value> = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.clean_list().await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_CLEAN_APPLY => {
            let params: CleanApplyParams = match parse_params(raw_params) {
                Ok(p) => p,
                Err((code, msg)) => return Some(err_response(id, code, msg, None)),
            };
            match ctx.sessions.clean_apply(params).await {
                Ok(res) => serialize_ok(id, &res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        METHOD_SYSTEM_STOP_ALL => {
            let reason = raw_params
                .get("reason")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            match ctx.sessions.stop_all(reason).await {
                Ok(res) => ok_response(id, res),
                Err(err) => {
                    let (code, msg, data) = err.to_rpc();
                    err_response(id, code, msg, data)
                }
            }
        }
        _ => return None,
    };
    Some(resp)
}

fn serialize_ok<T: Serialize>(id: Value, val: &T) -> RpcResponse {
    match serde_json::to_value(val) {
        Ok(v) => ok_response(id, v),
        Err(err) => err_response(id, -32603, err.to_string(), None),
    }
}

async fn write_attach_frame(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    frame: &AttachFrame,
) -> std::io::Result<()> {
    let encoded = frame.encode();
    writer.write_all(&encoded).await?;
    writer.flush().await
}

#[allow(clippy::too_many_arguments)]
async fn run_attach_session(
    mut read_half: tokio::net::unix::OwnedReadHalf,
    mut write_half: tokio::net::unix::OwnedWriteHalf,
    pending_bytes: Vec<u8>,
    initial_state: SessionState,
    handle: AttachHandle,
    mut state_rx: watch::Receiver<SessionState>,
    mut shutdown_rx: watch::Receiver<bool>,
    sessions: SessionService,
    session_id: octryx_core::SessionId,
) {
    let (mut ctrl, rx, initial_redraw) = handle.into_split();

    if write_attach_frame(&mut write_half, &AttachFrame::Data(initial_redraw))
        .await
        .is_err()
    {
        return;
    }

    let current_state = *state_rx.borrow_and_update();
    if current_state != initial_state {
        if write_attach_frame(&mut write_half, &AttachFrame::State(current_state))
            .await
            .is_err()
        {
            return;
        }
        if let SessionState::Exited { code } = current_state {
            let _ = write_attach_frame(&mut write_half, &AttachFrame::Exit(code)).await;
            return;
        }
    }

    let (pty_tx, mut pty_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    tokio::task::spawn_blocking(move || {
        while let Ok(chunk) = rx.recv() {
            if pty_tx.send(chunk).is_err() {
                break;
            }
        }
    });

    let mut in_buf = pending_bytes;
    let mut read_chunk = [0u8; 4096];
    let mut pty_closed = false;

    if !in_buf.is_empty() {
        match process_client_frames(&mut in_buf, &mut ctrl, &sessions, &session_id) {
            ClientFrameOutcome::Continue => {}
            ClientFrameOutcome::Detach => {
                ctrl.detach();
                return;
            }
            ClientFrameOutcome::Invalid(reason) => {
                tracing::warn!(
                    reason,
                    "frame inválido do cliente attach; encerrando conexão"
                );
                return;
            }
        }
    }

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            item = pty_rx.recv(), if !pty_closed => {
                match item {
                    Some(bytes) if !bytes.is_empty() => {
                        if write_attach_frame(&mut write_half, &AttachFrame::Data(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => {
                        pty_closed = true;
                    }
                }
            }
            res = state_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let st = *state_rx.borrow_and_update();
                if let SessionState::Exited { code } = st {
                    // Drena bytes pendentes do PTY antes de emitir State(Exited) e Exit.
                    let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(100);
                    if !pty_closed {
                        loop {
                            let rem = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            match tokio::time::timeout(rem, pty_rx.recv()).await {
                                Ok(Some(bytes)) if !bytes.is_empty() => {
                                    if write_attach_frame(&mut write_half, &AttachFrame::Data(bytes)).await.is_err() {
                                        return;
                                    }
                                }
                                Ok(Some(_)) => {}
                                Ok(None) | Err(_) => {
                                    break;
                                }
                            }
                        }
                    }
                    if write_attach_frame(&mut write_half, &AttachFrame::State(st)).await.is_err() {
                        break;
                    }
                    let _ = write_attach_frame(&mut write_half, &AttachFrame::Exit(code)).await;
                    break;
                }
                if write_attach_frame(&mut write_half, &AttachFrame::State(st)).await.is_err() {
                    break;
                }
            }
            res = read_half.read(&mut read_chunk) => {
                match res {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        in_buf.extend_from_slice(&read_chunk[..n]);
                        match process_client_frames(&mut in_buf, &mut ctrl, &sessions, &session_id) {
                            ClientFrameOutcome::Continue => {}
                            ClientFrameOutcome::Detach => {
                                ctrl.detach();
                                break;
                            }
                            ClientFrameOutcome::Invalid(reason) => {
                                tracing::warn!(reason, "frame inválido do cliente attach; encerrando conexão");
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
}

enum ClientFrameOutcome {
    Continue,
    Detach,
    Invalid(String),
}

fn process_client_frames(
    in_buf: &mut Vec<u8>,
    ctrl: &mut octryx_pty::AttachControl,
    sessions: &SessionService,
    session_id: &octryx_core::SessionId,
) -> ClientFrameOutcome {
    loop {
        match AttachFrame::decode(in_buf) {
            Ok(Some((frame, used))) => {
                in_buf.drain(..used);
                match frame {
                    AttachFrame::Data(bytes) => {
                        if !bytes.is_empty() && !is_terminal_dsr_reply(&bytes) {
                            sessions.note_human_input(session_id);
                        }
                        let _ = ctrl.write(&bytes);
                    }
                    AttachFrame::Resize { cols, rows } => {
                        if cols == 0 || rows == 0 {
                            return ClientFrameOutcome::Invalid(format!(
                                "resize com dimensão zero ({cols}x{rows})"
                            ));
                        }
                        let _ = ctrl.resize_client(cols, rows);
                    }
                    AttachFrame::Focus => {
                        let _ = ctrl.focus();
                    }
                    AttachFrame::Detach => {
                        return ClientFrameOutcome::Detach;
                    }
                    AttachFrame::Exit(_) | AttachFrame::State(_) => {
                        return ClientFrameOutcome::Invalid(
                            "frame exclusivo do servidor enviado pelo cliente".to_string(),
                        );
                    }
                }
            }
            Ok(None) => return ClientFrameOutcome::Continue,
            Err(err) => return ClientFrameOutcome::Invalid(err.to_string()),
        }
    }
}

fn is_terminal_dsr_reply(bytes: &[u8]) -> bool {
    let Some(body) = bytes
        .strip_prefix(b"\x1b[")
        .and_then(|b| b.strip_suffix(b"R"))
    else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let Some((row, col)) = text.split_once(';') else {
        return false;
    };
    !row.is_empty()
        && !col.is_empty()
        && row.bytes().all(|b| b.is_ascii_digit())
        && col.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::api::MethodClass;

    use crate::security::{effective_method_class, method_class};

    #[test]
    fn every_dispatched_method_has_a_method_class() {
        let all_methods: &[(&str, MethodClass)] = &[
            ("system.ping", MethodClass::Public),
            ("task.create", MethodClass::HumanAction),
            ("task.assign", MethodClass::HumanAction),
            ("task.cancel", MethodClass::HumanAction),
            (METHOD_TASK_RESUME, MethodClass::HumanAction),
            ("task.get", MethodClass::HumanRead),
            ("run.inspect", MethodClass::HumanRead),
            ("run.delivery", MethodClass::HumanRead),
            ("delivery.get", MethodClass::HumanRead),
            ("run.progress", MethodClass::HumanRead),
            ("doctor.permissions", MethodClass::HumanRead),
            ("events.list", MethodClass::HumanRead),
            ("events.subscribe", MethodClass::HumanRead),
            (METHOD_SESSION_SPAWN, MethodClass::HumanAction),
            (METHOD_SESSION_LIST, MethodClass::HumanRead),
            (METHOD_SESSION_GET, MethodClass::HumanRead),
            (METHOD_SESSION_METRICS, MethodClass::HumanRead),
            (METHOD_SESSION_KILL, MethodClass::HumanAction),
            (METHOD_SESSION_ATTACH, MethodClass::HumanAction),
            (METHOD_HOOK_REPORT, MethodClass::Agent),
            (METHOD_AGENT_WHOAMI, MethodClass::Agent),
            (METHOD_MSG_SEND, MethodClass::Agent),
            (METHOD_MSG_REPLY, MethodClass::Agent),
            (METHOD_INBOX_READ, MethodClass::Agent),
            (METHOD_INBOX_ACK, MethodClass::Agent),
            (METHOD_EVENTS_WAIT, MethodClass::Agent),
            (METHOD_AGENT_TASK_CREATE, MethodClass::Agent),
            (METHOD_AGENT_TASK_UPDATE_BASE, MethodClass::Agent),
            (METHOD_AGENT_SPAWN, MethodClass::Agent),
            (METHOD_AGENT_FLOW, MethodClass::Agent),
            (METHOD_AGENT_GITHUB, MethodClass::Agent),
            (METHOD_AGENT_REVIEW, MethodClass::Agent),
            (METHOD_AGENT_STATUS, MethodClass::Agent),
            (METHOD_AGENT_PLAYBOOK, MethodClass::Agent),
            (METHOD_TASK_SIGNAL, MethodClass::Agent),
            (METHOD_AGENT_HANDOFF_DONE, MethodClass::Agent),
            (METHOD_RUN_LIST, MethodClass::HumanRead),
            (METHOD_RUN_GET, MethodClass::HumanRead),
            (METHOD_RUN_PAUSE, MethodClass::HumanAction),
            (METHOD_RUN_RESUME, MethodClass::HumanAction),
            (METHOD_RUN_END, MethodClass::HumanAction),
            (METHOD_APPROVAL_LIST, MethodClass::HumanRead),
            (METHOD_GITHUB_ENABLE, MethodClass::HumanAction),
            (METHOD_APPROVAL_DECIDE, MethodClass::HumanAction),
            (METHOD_CLEAN_LIST, MethodClass::HumanRead),
            (METHOD_CLEAN_APPLY, MethodClass::HumanAction),
            (METHOD_SYSTEM_STOP_IDLE, MethodClass::HumanAction),
            (METHOD_SYSTEM_STOP_ALL, MethodClass::HumanAction),
        ];

        for (method, expected) in all_methods {
            assert_eq!(
                method_class(method),
                Some(*expected),
                "classe inesperada para método '{method}'"
            );
        }
        assert_eq!(method_class("unknown.method"), None);

        assert_eq!(
            effective_method_class(METHOD_RUN_PAUSE, &serde_json::json!({ "token": "t" })),
            Some(MethodClass::Agent)
        );
        assert_eq!(
            effective_method_class(
                METHOD_RUN_PAUSE,
                &serde_json::json!({ "token": "t", "run_id": "run-1" })
            ),
            Some(MethodClass::HumanAction)
        );
        assert_eq!(
            effective_method_class(METHOD_RUN_END, &serde_json::json!({ "token": "t" })),
            Some(MethodClass::Agent)
        );
        assert_eq!(
            effective_method_class(
                METHOD_RUN_END,
                &serde_json::json!({ "token": "t", "run_id": "run-1" })
            ),
            Some(MethodClass::HumanAction)
        );

        // Garante que qualquer novo braço adicionado ao dispatcher de rpc.rs também tenha classe.
        let src = include_str!("rpc.rs");
        let const_to_method = |ident: &str| -> Option<&'static str> {
            match ident {
                "METHOD_SESSION_SPAWN" => Some(METHOD_SESSION_SPAWN),
                "METHOD_SESSION_LIST" => Some(METHOD_SESSION_LIST),
                "METHOD_SESSION_GET" => Some(METHOD_SESSION_GET),
                "METHOD_SESSION_METRICS" => Some(METHOD_SESSION_METRICS),
                "METHOD_SESSION_KILL" => Some(METHOD_SESSION_KILL),
                "METHOD_SESSION_ATTACH" => Some(METHOD_SESSION_ATTACH),
                "METHOD_HOOK_REPORT" => Some(METHOD_HOOK_REPORT),
                "METHOD_AGENT_WHOAMI" => Some(METHOD_AGENT_WHOAMI),
                "METHOD_MSG_SEND" => Some(METHOD_MSG_SEND),
                "METHOD_MSG_REPLY" => Some(METHOD_MSG_REPLY),
                "METHOD_INBOX_READ" => Some(METHOD_INBOX_READ),
                "METHOD_INBOX_ACK" => Some(METHOD_INBOX_ACK),
                "METHOD_EVENTS_WAIT" => Some(METHOD_EVENTS_WAIT),
                "METHOD_AGENT_TASK_CREATE" => Some(METHOD_AGENT_TASK_CREATE),
                "METHOD_AGENT_TASK_UPDATE_BASE" => Some(METHOD_AGENT_TASK_UPDATE_BASE),
                "METHOD_AGENT_SPAWN" => Some(METHOD_AGENT_SPAWN),
                "METHOD_AGENT_FLOW" => Some(METHOD_AGENT_FLOW),
                "METHOD_AGENT_GITHUB" => Some(METHOD_AGENT_GITHUB),
                "METHOD_AGENT_REVIEW" => Some(METHOD_AGENT_REVIEW),
                "METHOD_AGENT_STATUS" => Some(METHOD_AGENT_STATUS),
                "METHOD_AGENT_PLAYBOOK" => Some(METHOD_AGENT_PLAYBOOK),
                "METHOD_TASK_SIGNAL" => Some(METHOD_TASK_SIGNAL),
                "METHOD_TASK_RESUME" => Some(METHOD_TASK_RESUME),
                "METHOD_AGENT_HANDOFF_DONE" => Some(METHOD_AGENT_HANDOFF_DONE),
                "METHOD_RUN_LIST" => Some(METHOD_RUN_LIST),
                "METHOD_RUN_GET" => Some(METHOD_RUN_GET),
                "METHOD_RUN_PAUSE" => Some(METHOD_RUN_PAUSE),
                "METHOD_RUN_RESUME" => Some(METHOD_RUN_RESUME),
                "METHOD_RUN_END" => Some(METHOD_RUN_END),
                "METHOD_APPROVAL_LIST" => Some(METHOD_APPROVAL_LIST),
                "METHOD_GITHUB_ENABLE" => Some(METHOD_GITHUB_ENABLE),
                "METHOD_APPROVAL_DECIDE" => Some(METHOD_APPROVAL_DECIDE),
                "METHOD_CLEAN_LIST" => Some(METHOD_CLEAN_LIST),
                "METHOD_CLEAN_APPLY" => Some(METHOD_CLEAN_APPLY),
                "METHOD_SYSTEM_STOP_IDLE" => Some(METHOD_SYSTEM_STOP_IDLE),
                "METHOD_SYSTEM_STOP_ALL" => Some(METHOD_SYSTEM_STOP_ALL),
                _ => None,
            }
        };

        let dispatcher_src = src.split("#[cfg(test)]").next().unwrap_or(src);
        for line in dispatcher_src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("METHOD_") {
                let ident_end = rest
                    .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .unwrap_or(rest.len());
                let ident = format!("METHOD_{}", &rest[..ident_end]);
                if rest[ident_end..].trim_start().starts_with("=>") {
                    let resolved = const_to_method(&ident).unwrap_or_else(|| {
                        panic!("constante {ident} no dispatcher sem mapeamento em method_class")
                    });
                    assert!(
                        method_class(resolved).is_some(),
                        "método {resolved} sem classe"
                    );
                }
            } else if trimmed.starts_with('"')
                && let Some(end_q) = trimmed[1..].find('"')
            {
                let after = trimmed[1 + end_q + 1..].trim_start();
                if after.starts_with("=>") {
                    let literal = &trimmed[1..1 + end_q];
                    assert!(
                        method_class(literal).is_some(),
                        "método literal '{literal}' no dispatcher sem classe em method_class"
                    );
                }
            }
        }
    }
}

//! Identificação do processo chamador (D30) e controle de acesso por classe de método (L1, L2).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use nix::unistd::{Pid, getsid};
use octryx_core::SessionId;
use octryx_core::api::{
    METHOD_AGENT_FLOW, METHOD_AGENT_GITHUB, METHOD_AGENT_HANDOFF_DONE, METHOD_AGENT_PLAYBOOK,
    METHOD_AGENT_REVIEW, METHOD_AGENT_SPAWN, METHOD_AGENT_STATUS, METHOD_AGENT_TASK_CREATE,
    METHOD_AGENT_TASK_UPDATE_BASE, METHOD_AGENT_WHOAMI, METHOD_APPROVAL_DECIDE,
    METHOD_APPROVAL_LIST, METHOD_CLEAN_APPLY, METHOD_CLEAN_LIST, METHOD_EVENTS_WAIT,
    METHOD_GITHUB_ENABLE, METHOD_HOOK_REPORT, METHOD_INBOX_ACK, METHOD_INBOX_READ,
    METHOD_MSG_REPLY, METHOD_MSG_SEND, METHOD_RUN_END, METHOD_RUN_GET, METHOD_RUN_LIST,
    METHOD_RUN_PAUSE, METHOD_RUN_RESUME, METHOD_SESSION_ATTACH, METHOD_SESSION_GET,
    METHOD_SESSION_KILL, METHOD_SESSION_LIST, METHOD_SESSION_SPAWN, METHOD_SYSTEM_STOP_ALL,
    METHOD_SYSTEM_STOP_IDLE, METHOD_TASK_RESUME, METHOD_TASK_SIGNAL, MethodClass,
};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::process::Command;

use crate::sessions::METHOD_SESSION_METRICS;

const MAX_ANCESTOR_DEPTH: usize = 64;
const PS_TIMEOUT: Duration = Duration::from_secs(2);

/// Identidade do processo conectado ao Unix socket da Control API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerIdentity {
    pub uid: u32,
    pub pid: u32,
}

/// Lê UID e PID do processo do outro lado do Unix socket.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub fn read_peer_identity(stream: &UnixStream) -> std::io::Result<PeerIdentity> {
    let cred = stream.peer_cred()?;
    let pid_raw = nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::LocalPeerPid)
        .map_err(|err| std::io::Error::from_raw_os_error(err as i32))?;
    let pid = u32::try_from(pid_raw).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "PID do peer inválido")
    })?;
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "PID do peer ausente",
        ));
    }
    Ok(PeerIdentity {
        uid: cred.uid(),
        pid,
    })
}

/// Lê UID e PID do processo do outro lado do Unix socket (Linux).
#[cfg(target_os = "linux")]
pub fn read_peer_identity(stream: &UnixStream) -> std::io::Result<PeerIdentity> {
    let creds = nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)
        .map_err(|err| std::io::Error::from_raw_os_error(err as i32))?;
    let pid = u32::try_from(creds.pid()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "PID do peer inválido")
    })?;
    if pid == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "PID do peer ausente",
        ));
    }
    Ok(PeerIdentity {
        uid: creds.uid(),
        pid,
    })
}

fn current_process_uid() -> std::io::Result<u32> {
    static UID: OnceLock<u32> = OnceLock::new();
    if let Some(uid) = UID.get() {
        return Ok(*uid);
    }
    let (a, _b) = std::os::unix::net::UnixStream::pair()?;
    a.set_nonblocking(true)?;
    let tokio_stream = UnixStream::from_std(a)?;
    let uid = tokio_stream.peer_cred()?.uid();
    let _ = UID.set(uid);
    Ok(uid)
}

/// Verifica se o UID do cliente corresponde ao UID do daemon.
#[must_use]
pub fn is_same_uid(peer_uid: u32) -> bool {
    current_process_uid().is_ok_and(|daemon_uid| peer_uid == daemon_uid)
}

fn match_pid_or_sid(pid: u32, live_pids: &HashMap<u32, SessionId>) -> Option<SessionId> {
    if let Some(sid) = live_pids.get(&pid) {
        return Some(sid.clone());
    }
    let Ok(raw_pid) = i32::try_from(pid) else {
        return None;
    };
    if let Ok(sid_pid) = getsid(Some(Pid::from_raw(raw_pid)))
        && let Ok(sid_u32) = u32::try_from(sid_pid.as_raw())
        && let Some(sid) = live_pids.get(&sid_u32)
    {
        return Some(sid.clone());
    }
    None
}

async fn read_parent_pid(pid: u32) -> Option<u32> {
    let mut cmd = Command::new("ps");
    cmd.args(["-o", "ppid=", "-p", &pid.to_string()])
        .kill_on_drop(true);
    let output = tokio::time::timeout(PS_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.trim().parse::<u32>().ok()
}

/// Determina se `peer_pid` está dentro da árvore de processos de alguma sessão viva.
///
/// Verifica primeiro `pid` e `getsid(pid)` contra `live_pids`, e em seguida sobe até 64
/// níveis na cadeia de `ppid` via `ps -o ppid= -p` com timeout explícito (cobre `setsid`).
pub async fn resolve_caller_session(
    peer_pid: u32,
    live_pids: &HashMap<u32, SessionId>,
) -> Option<SessionId> {
    if live_pids.is_empty() {
        return None;
    }
    if let Some(sid) = match_pid_or_sid(peer_pid, live_pids) {
        return Some(sid);
    }

    let mut cur = peer_pid;
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let Some(ppid) = read_parent_pid(cur).await else {
            break;
        };
        if ppid <= 1 || ppid == cur {
            break;
        }
        if let Some(sid) = match_pid_or_sid(ppid, live_pids) {
            return Some(sid);
        }
        cur = ppid;
    }
    None
}

/// Sonda da marca de confinamento do kernel (D52). Fica atrás de um trait só para o teste
/// injetar a resposta; em produção só existe [`OsProbe`] e nada a troca por config ou ambiente.
pub trait ConfinementProbe: Send + Sync + 'static {
    /// O processo `pid` está sob um sandbox do SO (ou não dá para verificar).
    fn is_confined(&self, pid: u32) -> bool;

    /// O processo `pid` ainda existe.
    fn is_alive(&self, pid: u32) -> bool {
        process_exists(pid)
    }

    /// O próprio daemon está confinado: então a marca não distingue ninguém.
    fn daemon_confined(&self) -> bool {
        self.is_confined(std::process::id())
    }
}

/// Sonda real, baseada em `octryx-confinement`.
pub struct OsProbe;

impl ConfinementProbe for OsProbe {
    fn is_confined(&self, pid: u32) -> bool {
        octryx_confinement::is_confined(pid)
    }
}

fn process_exists(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    match nix::sys::signal::kill(Pid::from_raw(raw), None) {
        Ok(()) => true,
        Err(err) => err != nix::errno::Errno::ESRCH,
    }
}

/// Chamada `HumanAction` sem sessão resolvida deve ser negada? Falha fechada: peer morto é
/// negado sempre; se o daemon também está confinado a marca não distingue e vale só a árvore.
#[must_use]
pub fn confinement_denies(
    class: Option<MethodClass>,
    caller_session: Option<&SessionId>,
    probe: &dyn ConfinementProbe,
    daemon_confined: bool,
    peer_pid: u32,
    confined_at_accept: bool,
) -> bool {
    if class != Some(MethodClass::HumanAction) || caller_session.is_some() {
        return false;
    }
    if !probe.is_alive(peer_pid) {
        return true;
    }
    if daemon_confined {
        return false;
    }
    confined_at_accept || probe.is_confined(peer_pid)
}

/// Classificação estática de um método da Control API (L2).
///
/// Para métodos polimórficos (`run.pause` e `run.end`), retorna [`MethodClass::HumanAction`]
/// como classe padrão; use [`effective_method_class`] para considerar a presença de `token`.
#[must_use]
pub fn method_class(method: &str) -> Option<MethodClass> {
    match method {
        "system.ping" => Some(MethodClass::Public),

        METHOD_AGENT_WHOAMI
        | METHOD_AGENT_TASK_CREATE
        | METHOD_AGENT_TASK_UPDATE_BASE
        | METHOD_AGENT_SPAWN
        | METHOD_AGENT_FLOW
        | METHOD_AGENT_GITHUB
        | METHOD_AGENT_REVIEW
        | METHOD_AGENT_STATUS
        | METHOD_AGENT_PLAYBOOK
        | METHOD_AGENT_HANDOFF_DONE
        | METHOD_MSG_SEND
        | METHOD_MSG_REPLY
        | METHOD_INBOX_READ
        | METHOD_INBOX_ACK
        | METHOD_EVENTS_WAIT
        | METHOD_TASK_SIGNAL
        | METHOD_HOOK_REPORT => Some(MethodClass::Agent),

        "task.get"
        | "run.inspect"
        | "run.delivery"
        | "delivery.get"
        | "run.progress"
        | "doctor.permissions"
        | "events.list"
        | "events.subscribe"
        | METHOD_SESSION_LIST
        | METHOD_SESSION_GET
        | METHOD_SESSION_METRICS
        | METHOD_RUN_LIST
        | METHOD_RUN_GET
        | METHOD_APPROVAL_LIST
        | METHOD_CLEAN_LIST
        | "policy.show" => Some(MethodClass::HumanRead),

        "task.create"
        | "task.assign"
        | "task.cancel"
        | METHOD_TASK_RESUME
        | METHOD_SESSION_SPAWN
        | METHOD_SESSION_KILL
        | METHOD_SESSION_ATTACH
        | METHOD_RUN_PAUSE
        | METHOD_RUN_END
        | METHOD_RUN_RESUME
        | METHOD_SYSTEM_STOP_IDLE
        | METHOD_SYSTEM_STOP_ALL
        | METHOD_GITHUB_ENABLE
        | METHOD_APPROVAL_DECIDE
        | METHOD_CLEAN_APPLY
        | "session.usage"
        | "policy.apply" => Some(MethodClass::HumanAction),

        _ => None,
    }
}

/// Classe efetiva de uma chamada considerando `params` (`run.pause` e `run.end` com `token`
/// e sem `run_id` pertencem à classe `Agent`; com `run_id` pertencem a `HumanAction`).
#[must_use]
pub fn effective_method_class(method: &str, params: &Value) -> Option<MethodClass> {
    if matches!(method, METHOD_RUN_PAUSE | METHOD_RUN_END) {
        let has_token = params.get("token").is_some_and(|v| !v.is_null());
        let has_run_id = params.get("run_id").is_some_and(|v| !v.is_null());
        if has_token && !has_run_id {
            return Some(MethodClass::Agent);
        }
        return Some(MethodClass::HumanAction);
    }
    method_class(method)
}

/// Verifica se o chamador (humano ou dentro de uma sessão) pode invocar `method`.
pub fn check_caller_access(
    caller_session: Option<&SessionId>,
    method: &str,
    params: &Value,
) -> Result<(), MethodClass> {
    if caller_session.is_some()
        && let Some(class) = effective_method_class(method, params)
        && class == MethodClass::HumanAction
    {
        return Err(class);
    }
    Ok(())
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn aplicar_politica_exige_humano_mesmo_com_yes() {
        let sessao = SessionId::new("sessao-teste").unwrap();
        let params = serde_json::json!({"yes": true});
        assert!(check_caller_access(Some(&sessao), "policy.apply", &params).is_err());
        assert!(check_caller_access(None, "policy.apply", &params).is_ok());
        assert!(check_caller_access(Some(&sessao), "policy.show", &params).is_ok());
    }

    #[test]
    fn github_enable_exige_humano_mesmo_com_token() {
        let params =
            serde_json::json!({"token":"token", "session_id":"lead", "repo":"example/repo"});
        assert_eq!(
            effective_method_class(METHOD_GITHUB_ENABLE, &params),
            Some(MethodClass::HumanAction)
        );
        for role in ["lead", "worker", "reviewer"] {
            let session = SessionId::new(role).unwrap();
            assert_eq!(
                check_caller_access(Some(&session), METHOD_GITHUB_ENABLE, &params),
                Err(MethodClass::HumanAction)
            );
        }
        assert!(check_caller_access(None, METHOD_GITHUB_ENABLE, &params).is_ok());
        assert!(confinement_denies(
            method_class(METHOD_GITHUB_ENABLE),
            None,
            &Sonda {
                confinado: true,
                vivo: true
            },
            false,
            12,
            false
        ));
    }

    #[test]
    fn clean_apply_exige_humano() {
        let sessao = SessionId::new("sessao-teste").unwrap();
        let params = serde_json::json!({});
        assert!(check_caller_access(Some(&sessao), METHOD_CLEAN_APPLY, &params).is_err());
        assert!(check_caller_access(None, METHOD_CLEAN_APPLY, &params).is_ok());
        assert!(check_caller_access(Some(&sessao), METHOD_CLEAN_LIST, &params).is_ok());
    }

    struct Sonda {
        confinado: bool,
        vivo: bool,
    }

    impl ConfinementProbe for Sonda {
        fn is_confined(&self, _pid: u32) -> bool {
            self.confinado
        }
        fn is_alive(&self, _pid: u32) -> bool {
            self.vivo
        }
    }

    #[test]
    fn confinamento_decide_so_acao_humana_sem_sessao() {
        use MethodClass::{Agent, HumanAction, HumanRead, Public};
        let sessao = SessionId::new("sessao-teste").unwrap();
        // (confinado, vivo, daemon confinado, classe) -> nega?
        let casos = [
            (true, true, false, HumanAction, true),
            (false, true, false, HumanAction, false),
            (true, false, false, HumanAction, true),
            (false, false, false, HumanAction, true),
            // Daemon confinado: a marca não distingue, vale a árvore; morto segue negado.
            (true, true, true, HumanAction, false),
            (false, true, true, HumanAction, false),
            (false, false, true, HumanAction, true),
            // Outras classes nunca passam por esta barreira.
            (true, true, false, Agent, false),
            (true, true, false, HumanRead, false),
            (true, true, false, Public, false),
            (true, false, false, Agent, false),
        ];
        for (confinado, vivo, daemon, classe, nega) in casos {
            let sonda = Sonda { confinado, vivo };
            assert_eq!(
                confinement_denies(Some(classe), None, &sonda, daemon, 1, confinado),
                nega,
                "confinado={confinado} vivo={vivo} daemon={daemon} classe={classe:?}"
            );
        }
        // Com sessão resolvida, quem decide é `check_caller_access`.
        let sonda = Sonda {
            confinado: true,
            vivo: true,
        };
        assert!(!confinement_denies(
            Some(HumanAction),
            Some(&sessao),
            &sonda,
            false,
            1,
            true
        ));
        // Método desconhecido não tem classe.
        assert!(!confinement_denies(None, None, &sonda, false, 1, true));
    }

    #[test]
    fn marca_do_accept_vale_mesmo_se_a_sonda_atual_diz_livre() {
        let sonda = Sonda {
            confinado: false,
            vivo: true,
        };
        assert!(confinement_denies(
            Some(MethodClass::HumanAction),
            None,
            &sonda,
            false,
            1,
            true
        ));
    }

    #[test]
    fn processo_proprio_existe_e_filho_reapado_nao() {
        assert!(process_exists(std::process::id()));
        let mut filho = std::process::Command::new("true").spawn().unwrap();
        let pid = filho.id();
        filho.wait().unwrap();
        assert!(!process_exists(pid));
    }
}

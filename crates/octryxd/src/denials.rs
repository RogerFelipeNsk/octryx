//! Parada da sessão por negações: agente que insiste depois de negado (F1).
//!
//! Conta negações da política e do humano por sessão. Ao atingir `[policy] max_consecutive_denials`
//! ou `max_session_denials`, a sessão nega comandos, escrita e MCP de terceiros até o humano decidir
//! o pedido aberto no fluxo de aprovações. O estado fica só em memória.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use octryx_core::api::{ApprovalRequest, HookAction, HookDecision};
use octryx_core::{SessionRole, TaskId};

use crate::approvals::DENIAL_STOP_TOOL;
use crate::guardrails::dispatch_notification;
use crate::sessions::{SessionEntry, SessionService, publish_agent_event};

/// Quantas negações recentes o pedido mostra.
const RECENT_DENIALS: usize = 5;
/// Depois de negado, só reabre o pedido se o agente tentar de novo passado este tempo.
const REOPEN_AFTER: ChronoDuration = ChronoDuration::minutes(5);
/// Janela entre a digitação do humano e o `UserPromptSubmit` do lead.
const HUMAN_PROMPT_WINDOW: Duration = Duration::from_secs(3);
/// Janela depois de um prompt injetado pelo daemon em que não dá para atribuir o prompt ao humano.
const DAEMON_INJECT_WINDOW: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(crate) struct RecentDenial {
    pub(crate) tool: String,
    pub(crate) summary: String,
    pub(crate) reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DenialLimit {
    Consecutive,
    Total,
}

impl DenialLimit {
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Consecutive => "max_consecutive_denials",
            Self::Total => "max_session_denials",
        }
    }
}

#[derive(Debug, Clone)]
enum StopRequest {
    /// Parou, ainda sem pedido aberto (ou a abertura falhou).
    Needed,
    /// Um chamador está abrindo o pedido.
    Opening,
    Open,
    DeniedAt(DateTime<Utc>),
}

#[derive(Debug, Clone)]
struct Stopped {
    limit: DenialLimit,
    n: u32,
    request: StopRequest,
}

/// Dados da parada, devolvidos uma única vez a quem a provocou.
#[derive(Debug, Clone)]
pub(crate) struct StopTrigger {
    pub(crate) limit: DenialLimit,
    pub(crate) n: u32,
    pub(crate) recent: Vec<RecentDenial>,
}

#[derive(Debug, Default)]
pub(crate) struct DenialState {
    consecutive: u32,
    total: u32,
    recent: VecDeque<RecentDenial>,
    stopped: Option<Stopped>,
    last_daemon_inject: Option<Instant>,
}

/// O que fazer com uma chamada coberta pela política em sessão parada.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StopGate {
    Run,
    Block,
    /// Bloqueia e abre um novo pedido (já reservado para quem recebe este valor).
    BlockAndReopen,
}

impl DenialState {
    pub(crate) fn gate(&mut self, now: DateTime<Utc>) -> StopGate {
        let Some(stop) = self.stopped.as_mut() else {
            return StopGate::Run;
        };
        let reopen = match stop.request {
            StopRequest::Needed => true,
            StopRequest::DeniedAt(at) => now - at >= REOPEN_AFTER,
            StopRequest::Opening | StopRequest::Open => false,
        };
        if reopen {
            stop.request = StopRequest::Opening;
            StopGate::BlockAndReopen
        } else {
            StopGate::Block
        }
    }

    /// Conta uma negação. Devolve a parada se este chamador a provocou.
    pub(crate) fn record_denial(
        &mut self,
        limits: (u32, u32),
        denial: RecentDenial,
    ) -> Option<StopTrigger> {
        if self.stopped.is_some() {
            return None;
        }
        self.consecutive += 1;
        self.total += 1;
        self.recent.push_back(denial);
        while self.recent.len() > RECENT_DENIALS {
            self.recent.pop_front();
        }
        let (max_consecutive, max_total) = limits;
        let (limit, n) = if max_consecutive > 0 && self.consecutive >= max_consecutive {
            (DenialLimit::Consecutive, max_consecutive)
        } else if max_total > 0 && self.total >= max_total {
            (DenialLimit::Total, max_total)
        } else {
            return None;
        };
        self.stopped = Some(Stopped {
            limit,
            n,
            request: StopRequest::Opening,
        });
        Some(StopTrigger {
            limit,
            n,
            recent: self.recent.iter().cloned().collect(),
        })
    }

    /// Ferramenta coberta permitida. Em sessão parada devolve `false` (a chamada deve ser negada).
    pub(crate) fn record_allowed(&mut self) -> bool {
        if self.stopped.is_some() {
            return false;
        }
        self.consecutive = 0;
        true
    }

    /// Mensagem digitada pelo humano: zera só a contagem seguida, e só fora da parada.
    pub(crate) fn human_prompt(&mut self) {
        if self.stopped.is_none() {
            self.consecutive = 0;
        }
    }

    pub(crate) fn mark_daemon_inject(&mut self) {
        self.last_daemon_inject = Some(Instant::now());
    }

    pub(crate) fn daemon_injected_recently(&self) -> bool {
        self.last_daemon_inject
            .is_some_and(|at| at.elapsed() < DAEMON_INJECT_WINDOW)
    }

    pub(crate) fn request_opened(&mut self) {
        if let Some(stop) = self.stopped.as_mut() {
            stop.request = StopRequest::Open;
        }
    }

    pub(crate) fn request_failed(&mut self) {
        if let Some(stop) = self.stopped.as_mut() {
            stop.request = StopRequest::Needed;
        }
    }

    pub(crate) fn request_denied(&mut self, now: DateTime<Utc>) {
        if let Some(stop) = self.stopped.as_mut() {
            stop.request = StopRequest::DeniedAt(now);
        }
    }

    /// Aprovação humana: zera as duas contagens e libera a sessão.
    pub(crate) fn reset(&mut self) {
        self.consecutive = 0;
        self.total = 0;
        self.recent.clear();
        self.stopped = None;
    }

    pub(crate) fn stopped_n(&self) -> Option<u32> {
        self.stopped.as_ref().map(|s| s.n)
    }

    #[cfg(test)]
    pub(crate) fn counts(&self) -> (u32, u32) {
        (self.consecutive, self.total)
    }
}

/// Texto curto e fixo devolvido ao agente enquanto a sessão está parada.
pub(crate) fn stop_reason(n: u32) -> String {
    format!(
        "parou após {n} negações; não tente o mesmo efeito por outro caminho; o humano foi avisado; explique o que precisava e espere"
    )
}

fn stop_request_command(entry: &SessionEntry, trigger: &StopTrigger) -> String {
    let limit = match trigger.limit {
        DenialLimit::Consecutive => "negações seguidas",
        DenialLimit::Total => "negações na sessão",
    };
    let mut out = format!(
        "sessão {} parada: limite de {} {limit} atingido ({})\núltimas negações:",
        entry.id,
        trigger.n,
        trigger.limit.key()
    );
    for d in &trigger.recent {
        out.push_str(&format!("\n- {}: {} ({})", d.tool, d.summary, d.reason));
    }
    out
}

impl SessionEntry {
    pub(crate) fn lock_denials(&self) -> std::sync::MutexGuard<'_, DenialState> {
        self.denials.lock().expect("denials mutex poisoned")
    }
}

impl SessionService {
    /// Chamada coberta em sessão parada: devolve a negação fixa (e reabre o pedido, se couber).
    pub(crate) async fn denial_stop_gate(&self, entry: &SessionEntry) -> Option<HookDecision> {
        let now = self.inner.clock.now();
        let (gate, n) = {
            let mut st = entry.lock_denials();
            let gate = st.gate(now);
            (gate, st.stopped_n())
        };
        let n = n?;
        if gate == StopGate::BlockAndReopen {
            self.open_denial_request(entry, None).await;
        }
        Some(stop_decision(n))
    }

    /// Chamada coberta e negada (regra, guarda ou humano). Abre o pedido se atingiu um limite.
    pub(crate) async fn count_denial(&self, entry: &SessionEntry, denial: RecentDenial) {
        let trigger = {
            let mut st = entry.lock_denials();
            st.record_denial(entry.policy.denial_limits(), denial)
        };
        if let Some(trigger) = trigger {
            self.open_denial_request(entry, Some(trigger)).await;
        }
    }

    /// Negação do humano que chegou depois do prazo do hook.
    pub(crate) async fn count_late_denial(&self, req: &ApprovalRequest) {
        let entry = self
            .inner
            .entries
            .read()
            .expect("entries rwlock poisoned")
            .get(&req.session_id)
            .cloned();
        if let Some(entry) = entry {
            let denial = RecentDenial {
                tool: req.tool.clone(),
                summary: req.summary.clone(),
                reason: "negado pelo humano".to_string(),
            };
            self.count_denial(&entry, denial).await;
        }
    }

    /// Ferramenta coberta permitida: zera a contagem seguida. `Some` se a sessão parou no meio.
    pub(crate) fn denial_allowed(&self, entry: &SessionEntry) -> Option<HookDecision> {
        let mut st = entry.lock_denials();
        if st.record_allowed() {
            None
        } else {
            st.stopped_n().map(stop_decision)
        }
    }

    /// Abre o pedido de parada e, na primeira vez (`trigger`), publica o evento e avisa o lead.
    async fn open_denial_request(&self, entry: &SessionEntry, trigger: Option<StopTrigger>) {
        let now = self.inner.clock.now();
        let task_id: Option<TaskId> = entry
            .info
            .lock()
            .expect("session info mutex poisoned")
            .task_id
            .clone();
        let recent = match &trigger {
            Some(t) => t.clone(),
            None => {
                let st = entry.lock_denials();
                let Some(stop) = st.stopped.as_ref() else {
                    return;
                };
                StopTrigger {
                    limit: stop.limit,
                    n: stop.n,
                    recent: st.recent.iter().cloned().collect(),
                }
            }
        };
        let command = stop_request_command(entry, &recent);
        let approval_id = format!("apr-{}", uuid::Uuid::new_v4().simple());
        let req = ApprovalRequest {
            approval_id: approval_id.clone(),
            session_id: entry.id.clone(),
            role: entry.role,
            task_id: task_id.clone(),
            tool: DENIAL_STOP_TOOL.to_string(),
            summary: format!("sessão parada por negações ({})", recent.limit.key()),
            command,
            command_truncated: false,
            workdir: entry.spec.workdir.display().to_string(),
            rule: Some(recent.limit.key().to_string()),
            targets: Vec::new(),
            requested_at: now,
            expires_at: now + crate::approvals::APPROVAL_WAIT_MAX_DURATION,
            waiting_decision: true,
        };
        let opened = self
            .enqueue_denial_stop(
                entry.role,
                entry.run_id.as_ref(),
                req.clone(),
                task_id.as_ref(),
            )
            .await;
        {
            let mut st = entry.lock_denials();
            if opened {
                st.request_opened();
            } else {
                st.request_failed();
            }
        }
        if !opened {
            return;
        }
        dispatch_notification(
            &entry.notify,
            "approval.requested",
            format!("Octryx: sessão parada por negações ({})", entry.id),
            req.summary.clone(),
        );
        entry.activity_notify.notify_waiters();
        if trigger.is_none() {
            return;
        }
        let payload = serde_json::json!({
            "session_id": entry.id,
            "limit": recent.limit.key(),
            "n": recent.n,
            "approval_id": approval_id,
            "recent": recent.recent.iter().map(|d| serde_json::json!({
                "tool": d.tool, "summary": d.summary, "reason": d.reason,
            })).collect::<Vec<_>>(),
        });
        let _ = publish_agent_event(
            &*self.inner.bus,
            &entry.id,
            "denial_limit",
            task_id.as_ref(),
            now,
            &payload,
        )
        .await;
        if entry.role == SessionRole::Worker
            && let Some(lead) = entry.lead_session_id.as_ref()
        {
            let body = format!(
                "[octryx] o worker {} parou após {} negações ({}); há um pedido de aprovação aberto ({approval_id}). Decida com `octryx approvals` ou avise o humano.",
                entry.id,
                recent.n,
                recent.limit.key()
            );
            self.publish_runtime_message(lead, task_id.as_ref(), body)
                .await;
        }
    }

    /// Prompt do harness: zera a contagem seguida do lead só se foi o humano que digitou.
    pub(crate) fn note_prompt_submitted(&self, entry: &SessionEntry) {
        if entry.role != SessionRole::Lead {
            return;
        }
        let typed = entry
            .last_human_input
            .lock()
            .expect("last_human_input mutex poisoned")
            .is_some_and(|at| at.elapsed() < HUMAN_PROMPT_WINDOW);
        let mut st = entry.lock_denials();
        if typed && !st.daemon_injected_recently() {
            st.human_prompt();
        }
    }
}

fn stop_decision(n: u32) -> HookDecision {
    HookDecision {
        action: HookAction::Deny,
        reason: stop_reason(n),
        rule: Some("denial_limit".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d() -> RecentDenial {
        RecentDenial {
            tool: "Bash".into(),
            summary: "rm".into(),
            reason: "x".into(),
        }
    }

    #[test]
    fn seguidas_param_e_permitida_zera_so_a_seguida() {
        let mut st = DenialState::default();
        assert!(st.record_denial((3, 20), d()).is_none());
        assert!(st.record_denial((3, 20), d()).is_none());
        assert!(st.record_allowed());
        assert_eq!(st.counts(), (0, 2));
        assert!(st.record_denial((3, 20), d()).is_none());
        assert!(st.record_denial((3, 20), d()).is_none());
        let t = st.record_denial((3, 20), d()).expect("para na 3a seguida");
        assert_eq!(t.limit, DenialLimit::Consecutive);
        assert_eq!(st.gate(Utc::now()), StopGate::Block);
        // Só um chamador recebe a parada.
        assert!(st.record_denial((3, 20), d()).is_none());
    }

    #[test]
    fn total_para_e_zero_desliga() {
        let mut st = DenialState::default();
        for i in 0..19 {
            assert!(st.record_denial((0, 20), d()).is_none(), "{i}");
            st.record_allowed();
        }
        let t = st.record_denial((0, 20), d()).expect("20 no total");
        assert_eq!(t.limit, DenialLimit::Total);
        let mut off = DenialState::default();
        for _ in 0..100 {
            assert!(off.record_denial((0, 0), d()).is_none());
        }
    }

    #[test]
    fn recentes_ficam_em_cinco_e_reabre_so_apos_cinco_minutos() {
        let mut st = DenialState::default();
        let mut trigger = None;
        for _ in 0..9 {
            trigger = trigger.or(st.record_denial((0, 9), d()));
        }
        assert_eq!(trigger.unwrap().recent.len(), 5);
        let now = Utc::now();
        st.request_opened();
        assert_eq!(st.gate(now), StopGate::Block);
        st.request_denied(now);
        assert_eq!(st.gate(now + ChronoDuration::minutes(4)), StopGate::Block);
        assert_eq!(
            st.gate(now + ChronoDuration::minutes(5)),
            StopGate::BlockAndReopen
        );
        assert_eq!(st.gate(now + ChronoDuration::minutes(6)), StopGate::Block);
        st.reset();
        assert_eq!(st.gate(now), StopGate::Run);
        assert_eq!(st.counts(), (0, 0));
    }

    #[test]
    fn prompt_do_humano_nao_zera_parada() {
        let mut st = DenialState::default();
        st.record_denial((3, 20), d());
        st.human_prompt();
        assert_eq!(st.counts(), (0, 1));
        for _ in 0..3 {
            st.record_denial((3, 20), d());
        }
        st.human_prompt();
        assert_eq!(st.counts().0, 3);
    }
}

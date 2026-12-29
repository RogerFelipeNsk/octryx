//! Janela em memória do daemon. Nenhum dado de ferramenta, cliente ou terminal.
use super::*;
use std::future::Future;

tokio::task_local! { static CALL: u64; }

pub(crate) struct Timing {
    origin: Instant,
    next: u64,
    last_pty_ms: Option<u64>,
    marks: VecDeque<(u64, u64, &'static str)>,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            origin: Instant::now(),
            next: 0,
            last_pty_ms: None,
            marks: VecDeque::new(),
        }
    }
}

impl Timing {
    fn elapsed(&self) -> u64 {
        self.origin
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    pub(super) fn silence_summary(&self) -> Value {
        let now = self.elapsed();
        let prior = self
            .marks
            .iter()
            .rev()
            .find(|(_, _, stage)| *stage != "no_signal");
        serde_json::json!({"elapsed_ms":now,"pty_age_ms":self.last_pty_ms.map(|t|now.saturating_sub(t)),
            "last_stage":prior.map(|m|m.2),"stage_age_ms":prior.map(|m|now.saturating_sub(m.0)),"retry_reason":null})
    }

    pub(super) fn snapshot(&self) -> Value {
        let mut activity = self.silence_summary();
        let last = self.marks.iter().rev().find(|m| {
            matches!(
                m.2,
                "pre_tool"
                    | "post_tool"
                    | "approval_wait"
                    | "turn_stop"
                    | "terminal_wait"
                    | "terminal_end"
                    | "no_signal"
                    | "allow"
                    | "deny"
            )
        });
        activity["last_signal"] = serde_json::json!(last.map(|m| m.2));
        activity["signal_age_ms"] =
            serde_json::json!(last.map(|m| self.elapsed().saturating_sub(m.0)));
        serde_json::json!({"activity":activity,"elapsed_ms":self.elapsed(),"last_pty_ms":self.last_pty_ms,
            "marks":self.marks, "retry_reason":null})
    }
}

impl SessionEntry {
    pub(super) fn mark(&self, stage: &'static str) {
        if self.adapter.id() != "kiro" {
            return;
        }
        let mut trace = self.timing.lock().expect("timing");
        let ms = trace.elapsed();
        if stage == "pty" {
            trace.last_pty_ms = Some(ms);
            return;
        }
        if trace.marks.len() >= 256 {
            trace.marks.pop_front();
        }
        trace
            .marks
            .push_back((ms, CALL.try_with(|v| *v).unwrap_or_default(), stage));
    }
}

pub(crate) struct Call(Arc<SessionEntry>, u64);
impl Call {
    pub(crate) async fn run<F: Future>(&self, stage: &'static str, future: F) -> F::Output {
        CALL.scope(self.1, async {
            self.0.mark(stage);
            let result = future.await;
            self.0.mark("rpc_ready");
            result
        })
        .await
    }
    pub(crate) async fn sent(self, success: bool) {
        CALL.scope(self.1, async {
            self.0.mark(if success {
                "response_sent"
            } else {
                "write_failed"
            })
        })
        .await;
    }
}
impl SessionService {
    pub(crate) fn trace_call(&self, token: &str) -> Option<Call> {
        let entry = self.authenticate(token).ok()?;
        if entry.adapter.id() != "kiro" {
            return None;
        }
        let n = {
            let mut trace = entry.timing.lock().expect("timing");
            trace.next += 1;
            trace.next
        };
        Some(Call(entry, n))
    }
}

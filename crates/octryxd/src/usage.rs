//! Contadores cumulativos declarados por sessão. Nunca gravar histórico ou mensagens.
use crate::{
    SessionError, SessionService,
    sessions::{SessionEntry, publish_agent_event_with_run},
};
use octryx_core::{OctryxConfig, SessionId, SessionRole};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tokens {
    input: u64,
    cached: u64,
    output: u64,
}
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    remaining_percent: u8,
    resets_at: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub tokens: Option<Tokens>,
    credits_milli: Option<u64>,
    account: Option<Account>,
    #[serde(default)]
    alert: Option<u8>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    session_id: SessionId,
    usage: Usage,
}

fn band(n: u8) -> Option<u8> {
    [10, 20, 30].into_iter().find(|v| n <= *v)
}
fn remaining(limit: u64, used: u64) -> u8 {
    (u128::from(limit.saturating_sub(used)) * 100 / u128::from(limit.max(1))) as u8
}
impl Usage {
    fn volume(&self) -> u64 {
        self.tokens.as_ref().map_or(0, |t| {
            t.input.saturating_sub(t.cached).saturating_add(t.output)
        })
    }
    fn update(&mut self, prev: Option<&Self>, now: i64) -> Result<Option<u8>, SessionError> {
        let bad = || {
            SessionError::InvalidParams(
                "contadores inválidos, regressivos ou janela expirada".into(),
            )
        };
        if self.tokens.is_none() && self.credits_milli.is_none() && self.account.is_none() {
            return Err(bad());
        }
        if self.tokens.as_ref().is_some_and(|t| t.cached > t.input)
            || self
                .account
                .as_ref()
                .is_some_and(|a| a.remaining_percent > 100 || a.resets_at <= now)
        {
            return Err(bad());
        }
        self.alert = None;
        if let Some(old) = prev {
            if let (Some(a), Some(b)) = (&old.tokens, &self.tokens)
                && (a.input > b.input
                    || a.cached > b.cached
                    || a.output > b.output
                    || a.input - a.cached > b.input - b.cached)
            {
                return Err(bad());
            }
            if self.tokens.is_none() {
                self.tokens = old.tokens.clone();
            }
            if self
                .credits_milli
                .zip(old.credits_milli)
                .is_some_and(|(current, previous)| current < previous)
            {
                return Err(bad());
            }
            self.credits_milli = self.credits_milli.or(old.credits_milli);
            if self.account.is_none() {
                self.account = old.account.clone();
            }
            if let (Some(a), Some(b)) = (&old.account, &self.account) {
                if b.resets_at < a.resets_at {
                    return Err(bad());
                }
                if a.resets_at == b.resets_at {
                    self.alert = old.alert;
                }
            }
        }
        if let Some(next) = self
            .account
            .as_ref()
            .filter(|a| a.resets_at > now)
            .and_then(|a| band(a.remaining_percent))
            && next < self.alert.unwrap_or(100)
        {
            self.alert = Some(next);
            return Ok(Some(next));
        }
        Ok(None)
    }
}

#[derive(Default, Serialize)]
pub(crate) struct DeliveryUsage {
    sessions: usize,
    with_tokens: usize,
    with_credits: usize,
    uncached_tokens: Option<u64>,
    credits_milli: Option<u64>,
    token_budget: Option<u64>,
}
impl DeliveryUsage {
    fn add(&mut self, usage: Option<&Usage>) {
        self.sessions += 1;
        let Some(usage) = usage else { return };
        if usage.tokens.is_some() {
            self.with_tokens += 1;
            self.uncached_tokens = Some(
                self.uncached_tokens
                    .unwrap_or(0)
                    .saturating_add(usage.volume()),
            );
        }
        if let Some(credits) = usage.credits_milli {
            self.with_credits += 1;
            self.credits_milli = Some(self.credits_milli.unwrap_or(0).saturating_add(credits));
        }
    }
}

impl SessionService {
    pub(crate) async fn delivery_usage(
        &self,
        id: &octryx_core::RunId,
    ) -> Result<DeliveryUsage, SessionError> {
        let ids = self
            .inner
            .runs
            .read()
            .expect("runs")
            .get(id)
            .ok_or_else(|| SessionError::RunNotFound(id.clone()))?
            .all_sessions
            .clone();
        let mut totals = DeliveryUsage {
            token_budget: std::fs::read_to_string(
                self.inner
                    .data_dir
                    .join("runs")
                    .join(id.as_str())
                    .join("config.toml"),
            )
            .ok()
            .and_then(|s| OctryxConfig::from_toml_str(&s).ok())
            .and_then(|cfg| cfg.run.token_budget),
            ..Default::default()
        };
        let mut seen = std::collections::HashSet::new();
        for sid in ids {
            if !seen.insert(sid.clone()) {
                continue;
            }
            match self.metrics(&sid).await {
                Ok(m) if m.run_id.as_ref() == Some(id) => totals.add(m.usage.as_ref()),
                Ok(_) | Err(SessionError::NotFound(_)) => totals.add(None),
                Err(e) => return Err(e),
            }
        }
        Ok(totals)
    }

    pub(crate) async fn report_usage(&self, mut report: Report) -> Result<Value, SessionError> {
        let _lock = self.inner.task_spawn_lock.lock().await;
        let m = self.metrics(&report.session_id).await?;
        let now = self.inner.clock.now();
        let alert = report.usage.update(m.usage.as_ref(), now.timestamp())?;
        if m.usage.as_ref() != Some(&report.usage) {
            publish_agent_event_with_run(
                &*self.inner.bus,
                &report.session_id,
                "usage",
                None,
                m.run_id.as_ref(),
                now,
                &report.usage,
            )
            .await?;
        }
        Ok(
            json!({"alert":alert,"action":match alert{Some(10)=>"consolidate",Some(20)=>"prepare_resume",Some(30)=>"one_worker",_=>"none"}}),
        )
    }

    pub(crate) async fn check_capacity(
        &self,
        lead: &SessionEntry,
        cfg: &OctryxConfig,
        profile: &str,
    ) -> Result<(), SessionError> {
        let Some(run) = &lead.run_id else {
            return Ok(());
        };
        let ids = self
            .inner
            .runs
            .read()
            .expect("runs")
            .get(run)
            .ok_or_else(|| SessionError::RunNotFound(run.clone()))?
            .all_sessions
            .clone();
        let now = self.inner.clock.now().timestamp();
        let mut total = 0u64;
        let mut agent = 0u64;
        let mut left = 100;
        let mut measured = false;
        let mut managed =
            cfg.run.token_budget.is_some() || cfg.run.agent_budgets.contains_key(profile);
        let client = &cfg.agents[profile].adapter;
        for sid in ids {
            let m = match self.metrics(&sid).await {
                Ok(m) => m,
                Err(SessionError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };
            if let Some(u) = m.usage {
                total = total.saturating_add(u.volume());
                if m.profile == profile {
                    agent = agent.saturating_add(u.volume());
                }
                if m.client == *client && u.tokens.is_some() {
                    measured = true;
                }
                if m.client == *client
                    && let Some(a) = u.account
                    && a.resets_at > now
                {
                    managed = true;
                    measured = true;
                    left = left.min(a.remaining_percent);
                }
            }
        }
        if let Some(limit) = cfg.run.token_budget {
            left = left.min(remaining(limit, total));
        }
        if let Some(limit) = cfg.run.agent_budgets.get(profile) {
            left = left.min(remaining(*limit, agent));
        }
        let routed = cfg
            .run
            .routes
            .values()
            .any(|r| !r.disabled && r.profiles().any(|p| p == profile));
        if !managed && !routed {
            return Ok(());
        }
        let busy = self
            .inner
            .entries
            .read()
            .expect("sessions")
            .values()
            .filter(|e| {
                e.run_id.as_ref() == Some(run) && e.role == SessionRole::Worker && !e.is_exited()
            })
            .count();
        if !measured && routed {
            left = left.min(30);
        }
        let cap = match band(left) {
            Some(10) => {
                return Err(SessionError::Guardrail(
                    "saldo até 10%, consolide a retomada".into(),
                ));
            }
            Some(20) => {
                return Err(SessionError::Guardrail(
                    "saldo até 20%, prepare a retomada".into(),
                ));
            }
            Some(30) => cfg.run.max_concurrent.min(1),
            _ => cfg.run.max_concurrent,
        };
        if busy >= cap as usize {
            return Err(SessionError::Guardrail(format!(
                "limite de {cap} workers simultâneos"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delivery_counts_known_zero_and_missing_reports_separately() {
        let mut totals = DeliveryUsage::default();
        totals.add(None);
        assert_eq!(totals.uncached_tokens, None);
        assert_eq!(totals.credits_milli, None);
        let credits = serde_json::from_value(json!({"credits_milli":0})).unwrap();
        totals.add(Some(&credits));
        assert_eq!(totals.credits_milli, Some(0));
        assert_eq!(totals.uncached_tokens, None);
        let tokens = serde_json::from_value(json!({
            "tokens":{"input":10,"cached":4,"output":1}
        }))
        .unwrap();
        totals.add(Some(&tokens));
        let both = serde_json::from_value(json!({
            "tokens":{"input":3,"cached":0,"output":2},"credits_milli":125
        }))
        .unwrap();
        totals.add(Some(&both));
        assert_eq!(totals.sessions, 4);
        assert_eq!(totals.with_tokens, 2);
        assert_eq!(totals.with_credits, 2);
        assert_eq!(totals.uncached_tokens, Some(12));
        assert_eq!(totals.credits_milli, Some(125));
    }

    #[test]
    fn cumulative_credits_reject_regressions_and_survive_partial_updates() {
        let old: Usage = serde_json::from_value(json!({"credits_milli":8})).unwrap();
        let mut report: Usage = serde_json::from_value(json!({"credits_milli":7})).unwrap();
        assert!(report.update(Some(&old), 0).is_err());
        let mut partial: Usage =
            serde_json::from_value(json!({"account":{"remaining_percent":20,"resets_at":50}}))
                .unwrap();
        assert_eq!(partial.update(Some(&old), 0).unwrap(), Some(20));
        assert_eq!(partial.credits_milli, Some(8));
        let mut retry = partial.clone();
        assert_eq!(retry.update(Some(&partial), 1).unwrap(), None);
    }
    #[test]
    fn budget_excludes_cache_and_credits_and_saturates() {
        let usage: Usage = serde_json::from_value(
            json!({"tokens":{"input":100,"cached":40,"output":10},"credits_milli":777}),
        )
        .unwrap();
        assert_eq!(usage.volume(), 70);
        assert_eq!(band(remaining(100, usage.volume())), Some(30));
        assert_eq!(band(remaining(100, 80)), Some(20));
        assert_eq!(band(remaining(100, u64::MAX)), Some(10));
        assert_eq!(remaining(0, 0), 0);
    }
}

//! Guardrails determinísticos (§14, J6) e notificação sem shell (J7).

use std::path::Path;
use std::process::Stdio;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use octryx_core::api::{TaskChecksPayload, TaskGuardrailPayload, TaskVerdictPayload};
use octryx_core::config::{GuardrailsConfig, NotifyConfig};
use octryx_core::{Participant, Task, TaskState, Verdict, VerdictItem};
use tracing::warn;

/// Retorna guardrail, minutos restantes e espera até entrar na janela de aviso.
pub(crate) fn deadline_warning(
    now: DateTime<Utc>,
    round_dl: DateTime<Utc>,
    idle_dl: DateTime<Utc>,
    total_dl: DateTime<Utc>,
    round_limit: std::time::Duration,
    total_limit: std::time::Duration,
) -> Option<(&'static str, u64, std::time::Duration)> {
    let (deadline, guardrail, limit) = if round_dl <= idle_dl && round_dl <= total_dl {
        (round_dl, "round_timeout", round_limit)
    } else if idle_dl <= total_dl {
        (idle_dl, "no_progress", round_limit)
    } else {
        (total_dl, "total_time", total_limit)
    };
    let remaining = (deadline - now)
        .to_std()
        .unwrap_or(std::time::Duration::ZERO);
    let threshold = (limit / 5).min(std::time::Duration::from_secs(600));
    if remaining > threshold {
        Some((
            guardrail,
            remaining.as_secs().div_ceil(60),
            remaining - threshold,
        ))
    } else {
        Some((
            guardrail,
            remaining.as_secs().div_ceil(60),
            std::time::Duration::ZERO,
        ))
    }
}

#[cfg(test)]
mod deadline_warning_tests {
    use super::deadline_warning;
    use chrono::{Duration as CD, TimeZone, Utc};
    use std::time::Duration;

    #[test]
    fn warns_for_nearest_deadline_and_uses_correct_guardrail() {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let result = deadline_warning(
            now,
            now + CD::minutes(30),
            now + CD::minutes(8),
            now + CD::minutes(40),
            Duration::from_secs(3600),
            Duration::from_secs(7200),
        )
        .unwrap();
        assert_eq!(result.0, "no_progress");
        assert_eq!(result.1, 8);
        assert_eq!(result.2, Duration::ZERO);
        assert!(
            deadline_warning(
                now,
                now + CD::minutes(50),
                now + CD::minutes(60),
                now + CD::minutes(70),
                Duration::from_secs(3600),
                Duration::from_secs(7200)
            )
            .unwrap()
            .2 > Duration::ZERO
        );
    }

    #[test]
    fn warning_threshold_caps_at_ten_minutes_and_uses_twenty_percent_for_short_limits() {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        let long = deadline_warning(
            now,
            now + CD::minutes(45),
            now + CD::minutes(50),
            now + CD::minutes(60),
            Duration::from_secs(7200),
            Duration::from_secs(7200),
        )
        .unwrap();
        assert_eq!(long.2, Duration::from_secs(35 * 60));
        let short = deadline_warning(
            now,
            now + CD::minutes(10),
            now + CD::minutes(11),
            now + CD::minutes(12),
            Duration::from_secs(10 * 60),
            Duration::from_secs(20 * 60),
        )
        .unwrap();
        assert_eq!(short.2, Duration::from_secs(8 * 60));
    }
}

use octryx_core::Event;

/// Resultado da avaliação de um guardrail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardrailAction {
    /// Escala a task para `ESCALATED` (`tasks.<id>.escalated`).
    Escalate(TaskGuardrailPayload),
    /// Bloqueia a task e encerra a sessão (`tasks.<id>.blocked`).
    Block(TaskGuardrailPayload),
}

/// Histórico derivado dos eventos `tasks.<id>.*` dentro da época atual (desde `started` ou
/// último `resumed` disparado pelo humano).
#[derive(Debug, Clone)]
pub struct TaskEpochHistory {
    pub epoch_started_at: DateTime<Utc>,
    pub round_started_at: DateTime<Utc>,
    pub previous_diff_hashes: Vec<String>,
    pub trailing_failure_signatures: Vec<String>,
    pub previous_verdicts: Vec<TaskVerdictPayload>,
    pub paused_in_epoch: ChronoDuration,
    pub paused_in_round: ChronoDuration,
    pub pause_intervals: Vec<(DateTime<Utc>, Option<DateTime<Utc>>)>,
}

impl TaskEpochHistory {
    /// Extrai a época atual a partir da sequência ordenada de eventos `tasks.<id>.*`.
    #[must_use]
    pub fn from_task_events(events: &[Event], fallback_started_at: DateTime<Utc>) -> Self {
        let epoch_start_idx = events
            .iter()
            .rposition(|ev| {
                ev.event_type == "started"
                    || (matches!(
                        ev.event_type.as_str(),
                        "resumed" | "review_resumed" | "checks_resumed"
                    ) && ev.source == Participant::Human)
            })
            .unwrap_or(0);

        let slice = if events.is_empty() {
            &[]
        } else {
            &events[epoch_start_idx..]
        };

        let epoch_started_at = slice.first().map_or(fallback_started_at, |ev| ev.ts);
        let mut round_started_at = epoch_started_at;
        let mut previous_diff_hashes = Vec::new();
        let mut trailing_failure_signatures = Vec::new();
        let mut previous_verdicts = Vec::new();

        for ev in slice {
            match ev.event_type.as_str() {
                "started" | "resumed" | "reassigned" => {
                    round_started_at = ev.ts;
                }
                "review_resumed" | "checks_resumed" if ev.source == Participant::Human => {
                    round_started_at = ev.ts;
                }
                "checks.passed" => {
                    if let Ok(payload) =
                        serde_json::from_value::<TaskChecksPayload>(ev.payload.clone())
                        && !payload.diff_hash.is_empty()
                    {
                        previous_diff_hashes.push(payload.diff_hash);
                    }
                    trailing_failure_signatures.clear();
                }
                "checks.failed" => {
                    if let Ok(payload) =
                        serde_json::from_value::<TaskChecksPayload>(ev.payload.clone())
                    {
                        if !payload.diff_hash.is_empty() {
                            previous_diff_hashes.push(payload.diff_hash);
                        }
                        if let Some(sig) = payload.failure_signature {
                            trailing_failure_signatures.push(sig);
                        } else {
                            trailing_failure_signatures.clear();
                        }
                    }
                }
                "changes_requested" => {
                    if let Ok(payload) =
                        serde_json::from_value::<TaskVerdictPayload>(ev.payload.clone())
                    {
                        previous_verdicts.push(payload);
                    }
                }
                _ => {}
            }
        }

        Self {
            epoch_started_at,
            round_started_at,
            previous_diff_hashes,
            trailing_failure_signatures,
            previous_verdicts,
            paused_in_epoch: ChronoDuration::zero(),
            paused_in_round: ChronoDuration::zero(),
            pause_intervals: Vec::new(),
        }
    }

    /// Aplica intervalos de pausa da run para descontar o tempo pausado dos guardrails (K6).
    #[must_use]
    pub fn with_pause_intervals(
        mut self,
        intervals: &[(DateTime<Utc>, Option<DateTime<Utc>>)],
        now: DateTime<Utc>,
    ) -> Self {
        self.paused_in_epoch =
            crate::runs::compute_paused_duration(intervals, self.epoch_started_at, now);
        self.paused_in_round =
            crate::runs::compute_paused_duration(intervals, self.round_started_at, now);
        self.pause_intervals = intervals.to_vec();
        self
    }
}

/// Avalia guardrails de tempo enquanto a task está em `IN_PROGRESS`.
#[must_use]
pub fn evaluate_in_progress_time(
    now: DateTime<Utc>,
    last_activity_at: DateTime<Utc>,
    history: &TaskEpochHistory,
    state: &TaskState,
    contract: &Task,
    config: &GuardrailsConfig,
) -> Option<GuardrailAction> {
    if let Some(esc) = check_total_time(
        now,
        history.epoch_started_at,
        history.paused_in_epoch,
        state.round,
        contract,
        config,
    ) {
        return Some(GuardrailAction::Escalate(esc));
    }

    let max_min = i64::from(contract.limits.max_minutes.min(config.max_minutes).max(1));
    let round_limit = ChronoDuration::minutes(max_min);
    let round_elapsed = (now - history.round_started_at) - history.paused_in_round;
    let paused_since_act =
        crate::runs::compute_paused_duration(&history.pause_intervals, last_activity_at, now);
    let idle_elapsed = (now - last_activity_at) - paused_since_act;

    if round_elapsed > round_limit {
        return Some(GuardrailAction::Block(TaskGuardrailPayload {
            guardrail: "round_timeout".to_string(),
            reason: format!(
                "rodada {} excedeu max_minutes={} ({} min decorridos)",
                state.round,
                max_min,
                round_elapsed.num_minutes()
            ),
            round: state.round,
        }));
    }

    if idle_elapsed > round_limit {
        return Some(GuardrailAction::Block(TaskGuardrailPayload {
            guardrail: "round_timeout".to_string(),
            reason: format!(
                "sessão sem atividade há {} min (limite max_minutes={})",
                idle_elapsed.num_minutes(),
                max_min
            ),
            round: state.round,
        }));
    }

    None
}

/// Avalia guardrails logo após o registro de `checks.passed` ou `checks.failed`.
///
/// `history` deve refletir os eventos **anteriores** ao `current_checks` atual.
#[must_use]
pub fn evaluate_post_checks(
    now: DateTime<Utc>,
    history: &TaskEpochHistory,
    state: &TaskState,
    contract: &Task,
    config: &GuardrailsConfig,
    current_checks: &TaskChecksPayload,
    checks_passed: bool,
) -> Option<TaskGuardrailPayload> {
    if let Some(esc) = check_total_time(
        now,
        history.epoch_started_at,
        history.paused_in_epoch,
        state.round,
        contract,
        config,
    ) {
        return Some(esc);
    }

    if !current_checks.diff_hash.is_empty()
        && history
            .previous_diff_hashes
            .last()
            .is_some_and(|prev| prev == &current_checks.diff_hash)
    {
        return Some(TaskGuardrailPayload {
            guardrail: "no_progress".to_string(),
            reason: format!(
                "sem progresso na rodada {}: diff idêntico ao da rodada anterior ({})",
                state.round,
                &current_checks.diff_hash[..current_checks.diff_hash.len().min(12)]
            ),
            round: state.round,
        });
    }

    if !checks_passed {
        if let Some(ref sig) = current_checks.failure_signature {
            let threshold = config.same_failure_threshold.max(1) as usize;
            let mut streak = 1usize;
            for prev_sig in history.trailing_failure_signatures.iter().rev() {
                if prev_sig == sig {
                    streak += 1;
                } else {
                    break;
                }
            }
            if streak >= threshold {
                return Some(TaskGuardrailPayload {
                    guardrail: "repeated_failure".to_string(),
                    reason: format!(
                        "mesma falha repetida {streak} vezes seguidas (limite same_failure_threshold={threshold})"
                    ),
                    round: state.round,
                });
            }
        }

        if let Some(esc) = check_max_rounds(state.round, contract, config) {
            return Some(esc);
        }
    }

    None
}

/// Avalia guardrails logo após o registro de `changes_requested` vindo da revisão oneshot.
///
/// `history` deve refletir os eventos **anteriores** ao veredito atual.
#[must_use]
pub fn evaluate_post_verdict_changes(
    now: DateTime<Utc>,
    history: &TaskEpochHistory,
    state: &TaskState,
    contract: &Task,
    config: &GuardrailsConfig,
    current_verdict: &Verdict,
) -> Option<TaskGuardrailPayload> {
    if let Some(esc) = check_total_time(
        now,
        history.epoch_started_at,
        history.paused_in_epoch,
        state.round,
        contract,
        config,
    ) {
        return Some(esc);
    }

    if let Some(reason) = detect_oscillation(&history.previous_verdicts, current_verdict) {
        return Some(TaskGuardrailPayload {
            guardrail: "oscillation".to_string(),
            reason,
            round: state.round,
        });
    }

    if let Some(esc) = check_max_rounds(state.round, contract, config) {
        return Some(esc);
    }

    None
}

fn check_total_time(
    now: DateTime<Utc>,
    epoch_started_at: DateTime<Utc>,
    paused_in_epoch: ChronoDuration,
    round: u32,
    contract: &Task,
    config: &GuardrailsConfig,
) -> Option<TaskGuardrailPayload> {
    let max_total = i64::from(
        contract
            .limits
            .max_total_minutes
            .min(config.max_total_minutes)
            .max(1),
    );
    let elapsed = (now - epoch_started_at) - paused_in_epoch;
    if elapsed > ChronoDuration::minutes(max_total) {
        Some(TaskGuardrailPayload {
            guardrail: "total_time".to_string(),
            reason: format!(
                "tempo total {} min excedeu max_total_minutes={}",
                elapsed.num_minutes(),
                max_total
            ),
            round,
        })
    } else {
        None
    }
}

fn check_max_rounds(
    round: u32,
    contract: &Task,
    config: &GuardrailsConfig,
) -> Option<TaskGuardrailPayload> {
    let limit = contract.limits.max_rounds.min(config.max_rounds).max(1);
    if round >= limit {
        Some(TaskGuardrailPayload {
            guardrail: "max_rounds".to_string(),
            reason: format!("limite de rodadas atingido ({round}/{limit})"),
            round,
        })
    } else {
        None
    }
}

fn item_key(item: &VerdictItem) -> (u32, Option<&str>) {
    (item.acceptance_ref, item.file.as_deref())
}

// Ausência na revisão anterior não implica aceite. Só comparamos instruções
// explícitas sobre o mesmo alvo, sem interpretar diferenças de redação como negação.
fn normalize_instruction(s: &str) -> String {
    s.trim()
        .trim_end_matches(['.', '!'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn opposite_instructions(left: &str, right: &str) -> bool {
    fn reversed(a: &str, b: &str) -> bool {
        if a.is_empty() {
            return false;
        }
        if ["não ", "nao ", "do not ", "don't "]
            .iter()
            .any(|prefix| b.strip_prefix(prefix) == Some(a))
        {
            return true;
        }
        for (positive, negative) in [
            ("adicionar", "remover"),
            ("incluir", "excluir"),
            ("manter", "remover"),
            ("permitir", "proibir"),
            ("ativar", "desativar"),
            ("adicionar", "excluir"),
            ("incluir", "remover"),
            ("preservar", "remover"),
            ("habilitar", "desabilitar"),
            ("exigir", "dispensar"),
            ("add", "remove"),
            ("include", "exclude"),
            ("retain", "remove"),
            ("keep", "remove"),
            ("enable", "disable"),
            ("allow", "forbid"),
        ] {
            if let Some((verb, target)) = a.split_once(' ')
                && verb == positive
                && !target.is_empty()
                && b.split_once(' ') == Some((negative, target))
            {
                return true;
            }
        }
        false
    }
    let (a, b) = (normalize_instruction(left), normalize_instruction(right));
    reversed(&a, &b) || reversed(&b, &a)
}

fn detect_oscillation(
    previous_verdicts: &[TaskVerdictPayload],
    current_verdict: &Verdict,
) -> Option<String> {
    let last = previous_verdicts.last()?;
    for (ci, cur) in current_verdict.items.iter().enumerate() {
        for (pi, prev) in last
            .verdict
            .items
            .iter()
            .enumerate()
            .filter(|(_, p)| item_key(p) == item_key(cur))
        {
            let (a, b) = (
                prev.suggestion.as_deref().unwrap_or(&prev.issue),
                cur.suggestion.as_deref().unwrap_or(&cur.issue),
            );
            // Uma troca explícita entre alternativas nomeadas na mesma decisão.
            let (na, nb) = (normalize_instruction(a), normalize_instruction(b));
            let (ia, ib) = (
                normalize_instruction(&prev.issue),
                normalize_instruction(&cur.issue),
            );
            let choice = ["usar abordagem ", "usar estratégia ", "use approach "]
                .iter()
                .any(|prefix| {
                    na.strip_prefix(prefix)
                        .zip(nb.strip_prefix(prefix))
                        .is_some_and(|(x, y)| {
                            !x.is_empty()
                                && !y.is_empty()
                                && x != y
                                && !x.contains(char::is_whitespace)
                                && !y.contains(char::is_whitespace)
                                && ia
                                    .strip_suffix(&na)
                                    .is_some_and(|prefix| ib.strip_suffix(&nb) == Some(prefix))
                        })
                });
            if opposite_instructions(a, b) || choice {
                return Some(format!(
                    "oscilação detectada em '{}' (critério {}): instruções opostas à rodada {} (item {} anterior, item {} atual)",
                    cur.file.as_deref().unwrap_or("<geral>"),
                    cur.acceptance_ref,
                    last.round,
                    pi + 1,
                    ci + 1
                ));
            }
        }
    }
    None
}

/// Dispara notificação assíncrona sem shell (J7) se `event_name` estiver em `notify.on`.
///
/// Nunca bloqueia o chamador; falhas de execução geram apenas log `warn!`.
pub fn dispatch_notification(
    notify: &NotifyConfig,
    event_name: &str,
    title: impl Into<String>,
    message: impl Into<String>,
) {
    if notify.command.is_empty() {
        return;
    }
    if !notify.on.iter().any(|e| e == event_name) {
        return;
    }
    let title = title.into();
    let message = message.into();
    let program = notify.command[0].clone();
    let args = notify_args(&notify.command, &title, &message);
    let event_label = event_name.to_string();

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            run_notify_command(&program, &args, &event_label).await;
        });
    }
}

/// Troca `{title}` e `{message}` nos argumentos do comando de notificação.
///
/// O texto pode vir de agentes. No `osascript` ele entra dentro de uma string do script, então
/// aspas e barras são escapadas para não virarem código. Vale também para configs já gravadas.
fn notify_args(command: &[String], title: &str, message: &str) -> Vec<String> {
    let is_osascript = Path::new(&command[0])
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("osascript"));
    let text = |raw: &str| {
        if is_osascript {
            raw.replace('\\', "\\\\").replace('"', "\\\"")
        } else {
            raw.to_string()
        }
    };
    let (title, message) = (text(title), text(message));
    command[1..]
        .iter()
        .map(|arg| {
            arg.replace("{title}", &title)
                .replace("{message}", &message)
        })
        .collect()
}

async fn run_notify_command(program: &str, args: &[String], event_label: &str) {
    let res = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    match res {
        Ok(status) if status.success() => {}
        Ok(status) => {
            warn!(
                program,
                event = event_label,
                code = ?status.code(),
                "comando de notificação retornou erro"
            );
        }
        Err(err) => {
            warn!(
                program,
                event = event_label,
                error = %err,
                "falha ao executar comando de notificação"
            );
        }
    }
}

#[cfg(test)]
mod notify_tests {
    use super::*;

    const HOSTILE: &str = r#"x" & (do shell script "echo executou") & "\"#;

    #[test]
    fn osascript_text_cannot_close_the_string() {
        let command = NotifyConfig::default().command;
        let args = notify_args(&command, "t", HOSTILE);
        assert_eq!(
            args[1],
            r#"display notification "x\" & (do shell script \"echo executou\") & \"\\" with title "t""#
        );
    }

    #[test]
    fn other_commands_receive_the_text_unchanged() {
        let command = ["notify-send".into(), "{title}".into(), "{message}".into()];
        assert_eq!(notify_args(&command, "t", HOSTILE), ["t", HOSTILE]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn osascript_treats_hostile_text_as_text() {
        let command = [
            "/usr/bin/osascript".to_string(),
            "-e".to_string(),
            "return \"{message}\"".to_string(),
        ];
        let out = std::process::Command::new(&command[0])
            .args(notify_args(&command, "t", HOSTILE))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), HOSTILE);
    }
}

#[cfg(test)]
mod oscillation_tests {
    use super::*;
    use serde_json::json;

    fn review(issue: &str, suggestion: &str) -> Verdict {
        serde_json::from_value(json!({"verdict":"changes_requested","summary":"review",
            "items":[{"file":"tests.rs","acceptance_ref":1,"issue":issue,"severity":"medium","suggestion":suggestion}]})).unwrap()
    }

    #[test]
    fn different_findings_are_not_reversals() {
        let mut history = vec![TaskVerdictPayload {
            round: 1,
            verdict: review("store", "adicionar teste do store"),
            reviewer_profile: "test".into(),
            attempts: 1,
        }];
        for next in [
            review("handler", "adicionar teste HTTP"),
            review("concorrência", "adicionar cobertura concorrente"),
            review("store", "adicionar teste do store com erro"),
        ] {
            assert!(detect_oscillation(&history, &next).is_none());
        }
        assert!(detect_oscillation(&history, &review("store", "remover teste do store")).is_some());
        assert!(
            detect_oscillation(&history, &review("store", "não adicionar teste do store"))
                .is_some()
        );
        let mut multiple = review("other", "incluir teste HTTP");
        multiple
            .items
            .extend(review("store", "EXCLUIR teste do store.").items);
        assert!(
            detect_oscillation(&history, &multiple)
                .unwrap()
                .contains("item 1 anterior, item 2 atual")
        );
        assert!(
            detect_oscillation(&history, &review("http", "excluir teste do handler")).is_none()
        );
        let mut gap = history[0].clone();
        gap.verdict.items.clear();
        history.push(gap);
        assert!(
            detect_oscillation(&history, &review("store", "adicionar teste do store")).is_none()
        );
    }
}

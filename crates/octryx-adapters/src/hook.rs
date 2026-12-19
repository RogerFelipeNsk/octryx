//! Normalização dos payloads de hook/notify de cada harness.
//!
//! É o que o futuro comando `octryx hook <harness> <evento>` vai chamar com o
//! stdin do processo de hook. O JSON original é preservado; só o id nativo da
//! sessão é extraído para um campo comum.

use serde_json::Value;

use crate::error::AdapterError;

/// Evento de hook já com o id nativo da sessão no mesmo lugar, qualquer que seja o harness.
#[derive(Debug, Clone, PartialEq)]
pub struct HookEvent {
    /// Id canônico: `claude-code`, `codex`, `antigravity` ou `pty-generic`.
    pub harness: String,
    /// Nome do evento (`UserPromptSubmit`, `notify`, `PreInvocation`, …).
    pub name: String,
    /// `session_id`, `thread-id` ou `conversationId`, quando o payload traz um.
    pub native_session_id: Option<String>,
    /// JSON original do stdin (ou `Null` se o stdin veio vazio).
    pub payload: Value,
}

/// Lê o stdin de um hook e normaliza harness, nome e id nativo.
///
/// Aliases aceitos: `claude` → `claude-code`; `agy` → `antigravity`;
/// `generic` → `pty-generic`. O nome passado pelo comando tem prioridade. Se
/// vier vazio, usa `hook_event_name`, `hookEventName`, `name` ou `type` do JSON.
pub fn parse_hook(harness: &str, name: &str, stdin: &[u8]) -> Result<HookEvent, AdapterError> {
    let harness_id = normalize_harness(harness);
    let text = std::str::from_utf8(stdin).map_err(|_| AdapterError::InvalidHook {
        harness: harness_id.clone(),
        name: name.to_string(),
        reason: "stdin não é UTF-8".to_string(),
    })?;
    let trimmed = text.trim();
    let payload = if trimmed.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(trimmed).map_err(|err| AdapterError::InvalidHook {
            harness: harness_id.clone(),
            name: name.to_string(),
            reason: format!("JSON inválido: {err}"),
        })?
    };
    let resolved = resolve_name(name, &payload);
    let resolved = if harness_id == "kiro" {
        normalize_kiro_event(&resolved)
    } else {
        resolved
    };
    if resolved.is_empty() {
        return Err(AdapterError::InvalidHook {
            harness: harness_id,
            name: name.to_string(),
            reason: "nome do evento vazio".to_string(),
        });
    }
    let mut payload = payload;
    if harness_id == "codex"
        && resolved == "PreToolUse"
        && let Some(object) = payload.as_object_mut()
        && object.get("tool_name").is_none()
        && let Some(command) = object
            .get("tool_input")
            .and_then(|input| input.get("command"))
            .cloned()
    {
        object.insert("tool_name".into(), Value::String("Bash".into()));
        object.insert("tool_input".into(), serde_json::json!({"command": command}));
    }
    let native_session_id = native_session_id(&harness_id, &payload);
    Ok(HookEvent {
        harness: harness_id,
        name: resolved,
        native_session_id,
        payload,
    })
}

fn normalize_kiro_event(name: &str) -> String {
    match name {
        "agentSpawn" => "AgentSpawn",
        "userPromptSubmit" => "UserPromptSubmit",
        "preToolUse" => "PreToolUse",
        "postToolUse" => "PostToolUse",
        "stop" => "Stop",
        other => other,
    }
    .to_string()
}

pub(crate) fn normalize_harness(harness: &str) -> String {
    match harness.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude_code" => "claude-code".to_string(),
        "codex" => "codex".to_string(),
        "agy" | "antigravity" => "antigravity".to_string(),
        "kiro" => "kiro".to_string(),
        "generic" | "pty-generic" | "pty_generic" => "pty-generic".to_string(),
        other => other.to_string(),
    }
}

fn resolve_name(name: &str, payload: &Value) -> String {
    let explicit = name.trim();
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    let Some(obj) = payload.as_object() else {
        return String::new();
    };
    for key in ["hook_event_name", "hookEventName", "name", "type"] {
        if let Some(value) = obj.get(key).and_then(Value::as_str)
            && !value.is_empty()
        {
            return value.to_string();
        }
    }
    String::new()
}

fn native_session_id(harness: &str, payload: &Value) -> Option<String> {
    let obj = payload.as_object()?;
    let keys: &[&str] = match harness {
        "claude-code" => &["session_id"],
        "codex" => &["thread-id", "thread_id"],
        "antigravity" => &["conversationId", "conversation_id"],
        "kiro" => &["session_id"],
        _ => &[
            "session_id",
            "thread-id",
            "thread_id",
            "conversationId",
            "conversation_id",
        ],
    };
    for key in keys {
        if let Some(value) = obj.get(*key).and_then(Value::as_str)
            && !value.is_empty()
        {
            return Some(value.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_each_harness_session_id() {
        let claude = parse_hook(
            "claude",
            "UserPromptSubmit",
            br#"{"session_id":"11111111-1111-1111-1111-111111111111","cwd":"/work"}"#,
        )
        .unwrap();
        assert_eq!(claude.harness, "claude-code");
        assert_eq!(
            claude.native_session_id.as_deref(),
            Some("11111111-1111-1111-1111-111111111111")
        );

        let codex = parse_hook(
            "codex",
            "notify",
            br#"{"type":"agent-turn-complete","thread-id":"thread-1"}"#,
        )
        .unwrap();
        assert_eq!(codex.native_session_id.as_deref(), Some("thread-1"));

        let agy = parse_hook(
            "agy",
            "",
            br#"{"hookEventName":"Stop","conversationId":"conv-1"}"#,
        )
        .unwrap();
        assert_eq!(agy.harness, "antigravity");
        assert_eq!(agy.name, "Stop");
        assert_eq!(agy.native_session_id.as_deref(), Some("conv-1"));
    }

    #[test]
    fn rejects_invalid_json_and_accepts_empty_stdin() {
        let err = parse_hook("codex", "notify", b"not-json").unwrap_err();
        assert!(matches!(err, AdapterError::InvalidHook { .. }));
        let event = parse_hook("claude-code", "SessionStart", b" \n").unwrap();
        assert!(event.payload.is_null());
        assert!(event.native_session_id.is_none());
    }

    #[test]
    fn kiro_normalizes_hook_names_and_native_session_id() {
        let event = parse_hook(
            "kiro",
            "preToolUse",
            br#"{"session_id":"sess_123","hook_event_name":"PreToolUse"}"#,
        )
        .unwrap();
        assert_eq!(event.name, "PreToolUse");
        assert_eq!(event.native_session_id.as_deref(), Some("sess_123"));
        for (input, expected) in [
            ("agentSpawn", "AgentSpawn"),
            ("userPromptSubmit", "UserPromptSubmit"),
            ("postToolUse", "PostToolUse"),
            ("stop", "Stop"),
        ] {
            assert_eq!(parse_hook("kiro", input, b"{}").unwrap().name, expected);
        }
    }
}

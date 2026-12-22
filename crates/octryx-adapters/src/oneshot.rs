//! Plano e extração da saída do revisor oneshot (Fase 4a).

use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::Value;

use crate::error::AdapterError;
use crate::plan::{FileLocation, PlannedFile};
use crate::spec::SessionSpec;

/// Extrai o motivo de falha emitido pelo harness.
pub fn reviewer_error_message(stdout: &str, stderr: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(stdout.trim()).ok();
    if let Some(value) = value.as_ref()
        && value.get("is_error").and_then(Value::as_bool) == Some(true)
        && let Some(result) = value.get("result").and_then(Value::as_str)
    {
        return Some(result.to_string());
    }
    for line in stdout.lines().rev() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            let kind = value
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if kind == "error" || kind == "turn.failed" {
                let error = value.get("error");
                if let Some(msg) = value
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| error.and_then(Value::as_str))
                    .or_else(|| error.and_then(|e| e.get("message")).and_then(Value::as_str))
                {
                    return Some(msg.to_string());
                }
            }
        }
    }
    if !stderr.trim().is_empty() {
        return Some(stderr.trim().to_string());
    }
    stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty() && serde_json::from_str::<Value>(line).is_err())
        .map(|s| s.trim().to_string())
}

/// Detecta apenas indisponibilidade temporária do provedor.
pub fn reviewer_temporarily_unavailable(message: &str) -> bool {
    static UNAVAILABLE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)hit your .{0,30}limit|usage limit|rate.?limit|too many requests|\b(429|529)\b|quota (exceeded|exhausted)|resource_exhausted|overloaded|cota (esgotada|excedida)").expect("regex válida")
    });
    UNAVAILABLE.is_match(message)
}

/// Nome do schema gravado em `session_dir`.
pub(crate) const VERDICT_SCHEMA_FILE: &str = "verdict.schema.json";

/// Arquivo do JSON Schema do veredito, sem marcador (o schema não admite `_octryx`).
pub(crate) fn schema_file(verdict_schema_json: &str) -> Result<PlannedFile, AdapterError> {
    let trimmed = verdict_schema_json.trim();
    if trimmed.is_empty() {
        return Err(AdapterError::InvalidAdapter {
            reason: "schema do veredito vazio".into(),
        });
    }
    let _: Value = serde_json::from_str(trimmed).map_err(|err| AdapterError::InvalidAdapter {
        reason: format!("schema do veredito não é JSON: {err}"),
    })?;
    let mut contents = trimmed.to_string();
    if !contents.ends_with('\n') {
        contents.push('\n');
    }
    Ok(PlannedFile {
        location: FileLocation::SessionDir,
        path: PathBuf::from(VERDICT_SCHEMA_FILE),
        contents,
        marker: false,
    })
}

/// Caminho absoluto do schema no `session_dir` da sessão.
pub(crate) fn schema_path(spec: &SessionSpec) -> String {
    spec.session_dir
        .join(VERDICT_SCHEMA_FILE)
        .display()
        .to_string()
}

/// Codex/`response_format` exige `required` com **todas** as chaves de `properties`.
/// O JSON Schema do `Verdict` (schemars) deixa `items` fora de `required` por causa de
/// `#[serde(default)]`; sem este ajuste o `codex exec --output-schema` responde 400.
pub(crate) fn codex_closed_schema(schema_json: &str) -> Result<String, AdapterError> {
    let mut value: Value =
        serde_json::from_str(schema_json.trim()).map_err(|err| AdapterError::InvalidAdapter {
            reason: format!("schema do veredito não é JSON: {err}"),
        })?;
    close_required(&mut value);
    let mut out =
        serde_json::to_string_pretty(&value).map_err(|err| AdapterError::InvalidAdapter {
            reason: err.to_string(),
        })?;
    if !out.ends_with('\n') {
        out.push('\n');
    }
    Ok(out)
}

fn close_required(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if let Some(props) = map.get("properties").and_then(Value::as_object) {
                let keys: Vec<Value> = props.keys().cloned().map(Value::String).collect();
                if !keys.is_empty() {
                    map.insert("required".to_string(), Value::Array(keys));
                }
            }
            for child in map.values_mut() {
                close_required(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                close_required(child);
            }
        }
        _ => {}
    }
}

pub(crate) fn parse_error(reason: impl Into<String>) -> AdapterError {
    AdapterError::InvalidAdapter {
        reason: reason.into(),
    }
}

/// Extrai o JSON do veredito do envelope `--output-format json` do Claude Code.
pub(crate) fn parse_claude(stdout: &str) -> Result<String, AdapterError> {
    let value = parse_json_value(stdout)?;
    if let Some(structured) = value.get("structured_output")
        && structured.is_object()
    {
        return json_object_text(structured);
    }
    if let Some(result) = value.get("result") {
        return coerce_json_object(result);
    }
    if value.get("verdict").is_some() {
        return json_object_text(&value);
    }
    Err(parse_error(
        "saída do Claude Code sem campo result nem veredito",
    ))
}

/// Extrai o JSON do veredito do NDJSON de `codex exec --json`.
pub(crate) fn parse_codex(stdout: &str) -> Result<String, AdapterError> {
    let mut last: Option<String> = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(text) = codex_agent_message_text(&value) {
            last = Some(text);
        }
    }
    if let Some(text) = last {
        return json_from_text(&text);
    }
    if let Ok(value) = parse_json_value(stdout)
        && value.get("verdict").is_some()
    {
        return json_object_text(&value);
    }
    Err(parse_error(
        "saída do Codex sem agent_message com JSON de veredito",
    ))
}

/// Extrai o JSON do veredito do envelope `--output-format json` (ou NDJSON) do `agy`.
pub(crate) fn parse_agy(stdout: &str) -> Result<String, AdapterError> {
    if let Ok(value) = parse_json_value(stdout) {
        if let Some(structured) = value.get("structured_output")
            && structured.is_object()
        {
            return json_object_text(structured);
        }
        if let Some(response) = value.get("response") {
            return coerce_json_object(response);
        }
        if value.get("verdict").is_some() {
            return json_object_text(&value);
        }
    }
    let mut last_err = parse_error("saída do agy sem response nem veredito");
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("event").and_then(Value::as_str) == Some("result")
            && let Some(response) = value
                .get("result")
                .and_then(|result| result.get("response"))
        {
            return coerce_json_object(response);
        }
        if let Some(response) = value.get("response") {
            match coerce_json_object(response) {
                Ok(text) => return Ok(text),
                Err(err) => last_err = err,
            }
        }
    }
    Err(last_err)
}

fn json_object_text(value: &Value) -> Result<String, AdapterError> {
    if value.is_object() {
        serde_json::to_string(value).map_err(|err| parse_error(err.to_string()))
    } else {
        Err(parse_error(
            "saída oneshot não é um objeto JSON".to_string(),
        ))
    }
}

fn coerce_json_object(value: &Value) -> Result<String, AdapterError> {
    match value {
        Value::Object(_) => json_object_text(value),
        Value::String(text) => json_from_text(text),
        _ => Err(parse_error(
            "campo de resultado não é objeto nem string JSON",
        )),
    }
}

fn json_from_text(text: &str) -> Result<String, AdapterError> {
    let trimmed = text.trim();
    let candidate = first_json_object(trimmed).unwrap_or(trimmed);
    let inner: Value = serde_json::from_str(candidate)
        .map_err(|_| parse_error("texto do resultado não contém JSON de objeto"))?;
    json_object_text(&inner)
}

fn parse_json_value(stdout: &str) -> Result<Value, AdapterError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(parse_error("saída oneshot vazia"));
    }
    let Some(from_brace) = trimmed.find('{').map(|idx| &trimmed[idx..]) else {
        return Err(parse_error("saída oneshot não é JSON"));
    };
    if let Ok(value) = serde_json::from_str::<Value>(from_brace) {
        return Ok(value);
    }
    if let Some(obj) = first_json_object(from_brace) {
        return serde_json::from_str(obj).map_err(|err| parse_error(err.to_string()));
    }
    Err(parse_error("saída oneshot não é JSON"))
}

fn first_json_object(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&byte| byte == b'{')?;
    let mut depth = 0i32;
    let mut in_str = false;
    let mut escape = false;
    for (idx, &byte) in bytes.iter().enumerate().skip(start) {
        if in_str {
            if escape {
                escape = false;
            } else if byte == b'\\' {
                escape = true;
            } else if byte == b'"' {
                in_str = false;
            }
            continue;
        }
        match byte {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return text.get(start..=idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn codex_agent_message_text(value: &Value) -> Option<String> {
    let item = value.get("item")?;
    let ty = item
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| item.get("item_type").and_then(Value::as_str))?;
    if ty != "agent_message" {
        return None;
    }
    item.get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            item.get("content")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_file_rejects_empty_and_non_json() {
        assert!(schema_file("  ").is_err());
        assert!(schema_file("not-json").is_err());
        let file = schema_file("{\"type\":\"object\"}").unwrap();
        assert_eq!(file.path, PathBuf::from(VERDICT_SCHEMA_FILE));
        assert!(!file.marker);
        assert!(file.contents.ends_with('\n'));
    }

    #[test]
    fn codex_closed_schema_puts_every_property_in_required() {
        let raw = r#"{
            "type":"object",
            "required":["summary","verdict"],
            "properties":{"items":{"type":"array"},"summary":{"type":"string"},"verdict":{"type":"string"}},
            "definitions":{"VerdictItem":{"type":"object","required":["issue"],"properties":{"file":{"type":"string"},"issue":{"type":"string"}}}}
        }"#;
        let closed: Value = serde_json::from_str(&codex_closed_schema(raw).unwrap()).unwrap();
        let req = closed["required"].as_array().unwrap();
        assert!(req.iter().any(|v| v == "items"));
        assert!(req.iter().any(|v| v == "summary"));
        assert!(req.iter().any(|v| v == "verdict"));
        let item_req = closed["definitions"]["VerdictItem"]["required"]
            .as_array()
            .unwrap();
        assert!(item_req.iter().any(|v| v == "file"));
        assert!(item_req.iter().any(|v| v == "issue"));
    }
}

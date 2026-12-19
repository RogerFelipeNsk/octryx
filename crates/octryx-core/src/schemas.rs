//! Geração de JSON Schemas a partir dos tipos Rust (§7, E7).

use schemars::schema_for;

use crate::domain::{Event, Message, Task, Verdict};

/// Gera todos os JSON Schemas versionados como pares `(nome_do_arquivo, conteudo_json)`.
pub fn generate_all() -> Result<Vec<(&'static str, String)>, serde_json::Error> {
    let entries = vec![
        (
            "task.schema.json",
            serde_json::to_string_pretty(&schema_for!(Task))?,
        ),
        (
            "event.schema.json",
            serde_json::to_string_pretty(&schema_for!(Event))?,
        ),
        (
            "message.schema.json",
            serde_json::to_string_pretty(&schema_for!(Message))?,
        ),
        (
            "verdict.schema.json",
            serde_json::to_string_pretty(&schema_for!(Verdict))?,
        ),
    ];
    Ok(entries
        .into_iter()
        .map(|(name, mut body)| {
            body.push('\n');
            (name, body)
        })
        .collect())
}

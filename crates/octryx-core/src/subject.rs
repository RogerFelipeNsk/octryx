//! Subjects hierárquicos e filtros com curingas (`*` e `>`).

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::ValidationError;
use crate::ids::{Participant, RunId, TaskId, validate_identifier};

fn validate_literal_token(
    token: &str,
    kind: &'static str,
    full: &str,
) -> Result<(), ValidationError> {
    if token.is_empty() {
        return Err(ValidationError::new(kind, full, "contém token vazio"));
    }
    for ch in token.chars() {
        if !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
            return Err(ValidationError::new(
                kind,
                full,
                format!("token '{token}' contém caractere inválido '{ch}'"),
            ));
        }
    }
    Ok(())
}

/// Endereço hierárquico de um evento (tokens separados por `.`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Subject(String);

impl Subject {
    /// Faz o parse e valida um subject literal (sem curingas).
    pub fn parse(raw: &str) -> Result<Self, ValidationError> {
        if raw.is_empty() {
            return Err(ValidationError::new("Subject", raw, "não pode ser vazio"));
        }
        for token in raw.split('.') {
            validate_literal_token(token, "Subject", raw)?;
        }
        Ok(Self(raw.to_string()))
    }

    /// Retorna o subject como `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Itera sobre os tokens do subject.
    pub fn tokens(&self) -> impl Iterator<Item = &str> {
        self.0.split('.')
    }

    /// Subject de ciclo de vida de run: `runs.<run>.<event>`.
    pub fn run(run_id: &RunId, event: &str) -> Result<Self, ValidationError> {
        Self::parse(&format!("runs.{run_id}.{event}"))
    }

    /// Subject de ciclo de vida de task: `tasks.<task>.<event>`.
    pub fn task(task_id: &TaskId, event: &str) -> Result<Self, ValidationError> {
        Self::parse(&format!("tasks.{task_id}.{event}"))
    }

    /// Subject de estado de sessão de agente: `agents.<agent>.<event>`.
    pub fn agent(agent_id: &str, event: &str) -> Result<Self, ValidationError> {
        validate_identifier(agent_id, "Subject")?;
        Self::parse(&format!("agents.{agent_id}.{event}"))
    }

    /// Subject de mensagem direta: `msgs.<participant>`.
    pub fn msg(participant: &Participant) -> Result<Self, ValidationError> {
        Self::parse(&format!("msgs.{participant}"))
    }

    /// Subject de tópico livre: `topics.<name>.<event>`.
    pub fn topic(name: &str, event: &str) -> Result<Self, ValidationError> {
        validate_literal_token(name, "Subject", name)?;
        Self::parse(&format!("topics.{name}.{event}"))
    }

    /// Subject de pedido ao Core: `requests.<action>`.
    pub fn request(action: &str) -> Result<Self, ValidationError> {
        Self::parse(&format!("requests.{action}"))
    }

    /// Subject de advisory interno: `advisories.<detail>`.
    pub fn advisory(detail: &str) -> Result<Self, ValidationError> {
        Self::parse(&format!("advisories.{detail}"))
    }
}

impl FromStr for Subject {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Subject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for Subject {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Serialize for Subject {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Subject {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Subject {
    fn schema_name() -> String {
        "Subject".to_string()
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("octryx_core::Subject")
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::String.into()),
            metadata: Some(Box::new(schemars::schema::Metadata {
                title: Some("Subject".to_string()),
                description: Some(
                    "Endereço hierárquico de evento com tokens [A-Za-z0-9_-] separados por '.'."
                        .to_string(),
                ),
                ..Default::default()
            })),
            string: Some(Box::new(schemars::schema::StringValidation {
                pattern: Some("^[A-Za-z0-9_-]+(\\.[A-Za-z0-9_-]+)*$".to_string()),
                ..Default::default()
            })),
            ..Default::default()
        }
        .into()
    }
}

/// Filtro de subscription para subjects (`*` casa 1 token; `>` casa 1 ou mais no final).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SubjectFilter(String);

impl SubjectFilter {
    /// Faz o parse e valida um filtro de subject.
    pub fn parse(raw: &str) -> Result<Self, ValidationError> {
        if raw.is_empty() {
            return Err(ValidationError::new(
                "SubjectFilter",
                raw,
                "não pode ser vazio",
            ));
        }
        let tokens: Vec<&str> = raw.split('.').collect();
        let last_idx = tokens.len() - 1;
        for (idx, token) in tokens.iter().enumerate() {
            match *token {
                "" => {
                    return Err(ValidationError::new(
                        "SubjectFilter",
                        raw,
                        "contém token vazio",
                    ));
                }
                "*" => {}
                ">" => {
                    if idx != last_idx {
                        return Err(ValidationError::new(
                            "SubjectFilter",
                            raw,
                            "curinga '>' só pode aparecer como último token",
                        ));
                    }
                }
                literal => validate_literal_token(literal, "SubjectFilter", raw)?,
            }
        }
        Ok(Self(raw.to_string()))
    }

    /// Retorna o filtro como `&str`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Verifica se o filtro casa com o `subject` fornecido.
    #[must_use]
    pub fn matches(&self, subject: &Subject) -> bool {
        let filter_tokens: Vec<&str> = self.0.split('.').collect();
        let subject_tokens: Vec<&str> = subject.as_str().split('.').collect();

        for (idx, f_tok) in filter_tokens.iter().enumerate() {
            if *f_tok == ">" {
                // `>` exige pelo menos um token restante no subject.
                return subject_tokens.len() > idx;
            }
            let Some(s_tok) = subject_tokens.get(idx) else {
                return false;
            };
            if *f_tok != "*" && f_tok != s_tok {
                return false;
            }
        }
        filter_tokens.len() == subject_tokens.len()
    }
}

impl FromStr for SubjectFilter {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for SubjectFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SubjectFilter {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Serialize for SubjectFilter {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SubjectFilter {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for SubjectFilter {
    fn schema_name() -> String {
        "SubjectFilter".to_string()
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("octryx_core::SubjectFilter")
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        schemars::schema::SchemaObject {
            instance_type: Some(schemars::schema::InstanceType::String.into()),
            metadata: Some(Box::new(schemars::schema::Metadata {
                title: Some("SubjectFilter".to_string()),
                description: Some(
                    "Filtro hierárquico de subjects; '*' casa 1 token e '>' no fim casa 1 ou mais."
                        .to_string(),
                ),
                ..Default::default()
            })),
            string: Some(Box::new(schemars::schema::StringValidation {
                pattern: Some("^(([A-Za-z0-9_-]+|\\*)\\.)*([A-Za-z0-9_-]+|\\*|>)$".to_string()),
                ..Default::default()
            })),
            ..Default::default()
        }
        .into()
    }
}

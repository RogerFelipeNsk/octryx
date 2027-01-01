//! Identificadores tipados e participantes do Octryx.

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use ulid::Ulid;

use crate::error::ValidationError;

const MAX_IDENT_LEN: usize = 64;

/// Valida identificadores no padrão `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`.
pub(crate) fn validate_identifier(value: &str, kind: &'static str) -> Result<(), ValidationError> {
    if value.is_empty() {
        return Err(ValidationError::new(kind, value, "não pode ser vazio"));
    }
    if value.len() > MAX_IDENT_LEN {
        return Err(ValidationError::new(
            kind,
            value,
            format!("excede o limite de {MAX_IDENT_LEN} caracteres"),
        ));
    }
    let mut chars = value.chars();
    if let Some(first) = chars.next()
        && !first.is_ascii_alphanumeric()
    {
        return Err(ValidationError::new(
            kind,
            value,
            "deve começar com caractere alfanumérico ASCII",
        ));
    }
    for ch in chars {
        if !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
            return Err(ValidationError::new(
                kind,
                value,
                format!(
                    "contém caractere não permitido '{ch}' (permitidos: A-Z, a-z, 0-9, _, -; sem ponto)"
                ),
            ));
        }
    }
    Ok(())
}

fn string_schema_with_pattern(
    title: &str,
    description: &str,
    pattern: &str,
) -> schemars::schema::Schema {
    schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::InstanceType::String.into()),
        metadata: Some(Box::new(schemars::schema::Metadata {
            title: Some(title.to_string()),
            description: Some(description.to_string()),
            ..Default::default()
        })),
        string: Some(Box::new(schemars::schema::StringValidation {
            pattern: Some(pattern.to_string()),
            ..Default::default()
        })),
        ..Default::default()
    }
    .into()
}

macro_rules! define_ident_newtype {
    ($name:ident, $kind_label:literal, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Constrói e valida o identificador.
            pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
                let raw = value.into();
                validate_identifier(&raw, $kind_label)?;
                Ok(Self(raw))
            }

            /// Retorna a representação em `&str`.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
            where
                D: Deserializer<'de>,
            {
                let raw = String::deserialize(deserializer)?;
                Self::new(raw).map_err(serde::de::Error::custom)
            }
        }

        impl JsonSchema for $name {
            fn schema_name() -> String {
                $kind_label.to_string()
            }

            fn schema_id() -> Cow<'static, str> {
                Cow::Borrowed(concat!("octryx_core::", $kind_label))
            }

            fn json_schema(
                _gen: &mut schemars::r#gen::SchemaGenerator,
            ) -> schemars::schema::Schema {
                string_schema_with_pattern($kind_label, $doc, "^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$")
            }
        }
    };
}

define_ident_newtype!(
    TaskId,
    "TaskId",
    "Identificador único de uma task (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`, sem ponto)."
);

define_ident_newtype!(
    SessionId,
    "SessionId",
    "Identificador de uma sessão de agente (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`, sem ponto)."
);

define_ident_newtype!(
    DeliveryId,
    "DeliveryId",
    "Identificador de uma entrega no projeto, persistente entre execuções."
);

define_ident_newtype!(
    RunId,
    "RunId",
    "Identificador único de uma run (`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`, sem ponto)."
);

/// Identificador único de evento no formato ULID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(Ulid);

impl EventId {
    /// Gera um novo `EventId` baseado no instante atual.
    #[must_use]
    pub fn new() -> Self {
        Self(Ulid::generate())
    }

    /// Cria a partir de um `ulid::Ulid`.
    #[must_use]
    pub const fn from_ulid(ulid: Ulid) -> Self {
        Self(ulid)
    }

    /// Faz o parse de uma string ULID (Crockford Base32, 26 caracteres).
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        Ulid::from_string(value)
            .map(Self)
            .map_err(|err| ValidationError::new("EventId", value, err.to_string()))
    }

    /// Retorna o `Ulid` subjacente.
    #[must_use]
    pub const fn as_ulid(&self) -> Ulid {
        self.0
    }
}

impl Default for EventId {
    fn default() -> Self {
        Self::new()
    }
}

impl FromStr for EventId {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl Serialize for EventId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0.to_string())
    }
}

impl<'de> Deserialize<'de> for EventId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for EventId {
    fn schema_name() -> String {
        "EventId".to_string()
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("octryx_core::EventId")
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        string_schema_with_pattern(
            "EventId",
            "Identificador ULID de 26 caracteres em Crockford Base32.",
            "^[0-7][0-9A-HJKMNP-TV-Z]{25}$",
        )
    }
}

/// Participante do sistema (`core`, `human` ou identificador de agente).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Participant {
    /// Núcleo determinístico (`octryxd`).
    Core,
    /// Operador humano.
    Human,
    /// Agente identificado pelo seu id (ex.: `codex-1`, `lead`).
    Agent(String),
}

impl Participant {
    /// Cria um `Participant` a partir de string, validando ids de agente.
    pub fn parse(value: &str) -> Result<Self, ValidationError> {
        match value {
            "core" => Ok(Self::Core),
            "human" => Ok(Self::Human),
            other => {
                validate_identifier(other, "Participant")?;
                Ok(Self::Agent(other.to_string()))
            }
        }
    }

    /// Cria um participante agente validando o identificador.
    pub fn agent(id: impl Into<String>) -> Result<Self, ValidationError> {
        let raw = id.into();
        if raw == "core" || raw == "human" {
            return Err(ValidationError::new(
                "Participant",
                raw,
                "id de agente não pode ser reservado ('core' ou 'human')",
            ));
        }
        validate_identifier(&raw, "Participant")?;
        Ok(Self::Agent(raw))
    }

    /// Retorna a representação textual canônica.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Core => "core",
            Self::Human => "human",
            Self::Agent(id) => id,
        }
    }
}

impl FromStr for Participant {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl fmt::Display for Participant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Participant {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Participant {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl JsonSchema for Participant {
    fn schema_name() -> String {
        "Participant".to_string()
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed("octryx_core::Participant")
    }

    fn json_schema(_gen: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        string_schema_with_pattern(
            "Participant",
            "Participante do Octryx: 'core', 'human' ou identificador de agente.",
            "^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$",
        )
    }
}

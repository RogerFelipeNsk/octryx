//! Modelo e esforço por perfil (`[agents.<nome>] model` e `effort`).

use octryx_core::AgentProfile;

use crate::{Adapter, AdapterError};

/// Como um harness recebe o esforço de raciocínio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortOption {
    /// Flag própria (`--effort high`).
    Flag(&'static str),
    /// Chave de config passada com `-c chave="valor"` (Codex).
    Config(&'static str),
}

/// Opções de linha de comando com que um harness escolhe modelo e esforço.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelOptions {
    /// Flag do modelo e, se houver, a forma curta.
    pub model: &'static [&'static str],
    /// Forma de passar o esforço.
    pub effort: EffortOption,
}

impl ModelOptions {
    /// `--model` e `--effort`, usados por Claude Code, Antigravity e Kiro.
    pub const FLAGS: Self = Self {
        model: &["--model"],
        effort: EffortOption::Flag("--effort"),
    };
}

/// Argumentos de modelo e esforço do perfil para este harness.
///
/// O que o usuário já passou em `user_args` tem prioridade: repetir a flag faz alguns harnesses
/// recusarem o comando.
pub fn profile_model_args<A: Adapter + ?Sized>(
    adapter: &A,
    profile: &AgentProfile,
    user_args: &[String],
) -> Result<Vec<String>, AdapterError> {
    if profile.model.is_none() && profile.effort.is_none() {
        return Ok(Vec::new());
    }
    let options = adapter
        .model_options()
        .ok_or_else(|| AdapterError::InvalidAdapter {
            reason: format!(
                "o adapter '{}' não aceita `model` nem `effort` no perfil",
                adapter.id()
            ),
        })?;
    let mut args = Vec::new();
    if let Some(model) = &profile.model {
        validate("model", model)?;
        if !has_flag(user_args, options.model) && !has_config(user_args, "model") {
            args.extend([options.model[0].to_string(), model.clone()]);
        }
    }
    if let Some(effort) = &profile.effort {
        validate("effort", effort)?;
        match options.effort {
            EffortOption::Flag(flag) if !has_flag(user_args, &[flag]) => {
                args.extend([flag.to_string(), effort.clone()]);
            }
            EffortOption::Config(key) if !has_config(user_args, key) => {
                args.extend(["-c".to_string(), format!("{key}=\"{effort}\"")]);
            }
            _ => {}
        }
    }
    Ok(args)
}

/// Recusa valores que o harness poderia ler como outra opção ou que quebrariam o TOML do `-c`.
fn validate(field: &str, value: &str) -> Result<(), AdapterError> {
    let valid = value.starts_with(|c: char| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@[]".contains(c));
    if valid {
        Ok(())
    } else {
        Err(AdapterError::InvalidAdapter {
            reason: format!("`{field}` inválido no perfil: '{value}'"),
        })
    }
}

fn has_flag(args: &[String], flags: &[&str]) -> bool {
    args.iter().any(|arg| {
        flags.iter().any(|flag| {
            arg == flag
                || arg
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('=') || !flag.starts_with("--"))
        })
    })
}

fn has_config(args: &[String], key: &str) -> bool {
    args.iter().enumerate().any(|(index, arg)| {
        let config = if arg == "-c" || arg == "--config" {
            args.get(index + 1).map(String::as_str)
        } else {
            arg.strip_prefix("--config=")
                .or_else(|| arg.strip_prefix("-c"))
        };
        config
            .and_then(|config| config.split_once('='))
            .is_some_and(|(name, _)| name.trim() == key)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AntigravityAdapter, ClaudeAdapter, CodexAdapter, GenericAdapter, KiroAdapter};

    fn profile(model: Option<&str>, effort: Option<&str>) -> AgentProfile {
        AgentProfile {
            command: "x".to_string(),
            adapter: "x".to_string(),
            model: model.map(str::to_string),
            effort: effort.map(str::to_string),
            env_allow: Vec::new(),
            sandbox_writable: Vec::new(),
        }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_string()).collect()
    }

    #[test]
    fn each_harness_gets_its_own_options() {
        let both = profile(Some("m-1"), Some("high"));
        let flags = strings(&["--model", "m-1", "--effort", "high"]);
        assert_eq!(
            profile_model_args(&ClaudeAdapter::new(), &both, &[]).unwrap(),
            flags
        );
        assert_eq!(
            profile_model_args(&AntigravityAdapter::new(), &both, &[]).unwrap(),
            flags
        );
        assert_eq!(
            profile_model_args(&KiroAdapter::new(), &both, &[]).unwrap(),
            flags
        );
        assert_eq!(
            profile_model_args(&CodexAdapter::new(), &both, &[]).unwrap(),
            strings(&["--model", "m-1", "-c", "model_reasoning_effort=\"high\""])
        );
        let only_effort = profile(None, Some("low"));
        assert_eq!(
            profile_model_args(&ClaudeAdapter::new(), &only_effort, &[]).unwrap(),
            strings(&["--effort", "low"])
        );
    }

    #[test]
    fn command_line_wins_over_the_profile() {
        let both = profile(Some("m-1"), Some("high"));
        for user in [
            &["--model", "other"][..],
            &["--model=other"],
            &["-m", "other"],
            &["-mother"],
            &["-c", "model=\"other\""],
        ] {
            assert_eq!(
                profile_model_args(&CodexAdapter::new(), &both, &strings(user)).unwrap(),
                strings(&["-c", "model_reasoning_effort=\"high\""]),
                "{user:?}"
            );
        }
        assert_eq!(
            profile_model_args(
                &CodexAdapter::new(),
                &both,
                &strings(&["-c", "model_reasoning_effort=\"low\""])
            )
            .unwrap(),
            strings(&["--model", "m-1"])
        );
        assert_eq!(
            profile_model_args(
                &ClaudeAdapter::new(),
                &both,
                &strings(&["--effort=low", "--mcp-config", "x"])
            )
            .unwrap(),
            strings(&["--model", "m-1"])
        );
    }

    #[test]
    fn rejects_unsupported_adapters_and_values_that_look_like_options() {
        let generic =
            GenericAdapter::new("x", ">", None, std::time::Duration::from_secs(1)).unwrap();
        assert!(profile_model_args(&generic, &profile(None, None), &[]).is_ok());
        assert!(profile_model_args(&generic, &profile(Some("m-1"), None), &[]).is_err());
        for bad in ["", "--dangerously-skip-permissions", "a b", "a\"b", "a\nb"] {
            assert!(
                profile_model_args(&ClaudeAdapter::new(), &profile(Some(bad), None), &[]).is_err()
            );
            assert!(
                profile_model_args(&CodexAdapter::new(), &profile(None, Some(bad)), &[]).is_err()
            );
        }
        assert!(
            profile_model_args(
                &ClaudeAdapter::new(),
                &profile(Some("claude-opus-5-5[1m]"), None),
                &[]
            )
            .is_ok()
        );
    }
}

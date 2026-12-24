//! Adapters por harness: plano de spawn por sessão e detecção de estado.
//!
//! A Trilha B da EXEC-003 não depende de `octryx-pty` nem de `octryx-bus` (F2).
//! Quem liga o PTY, os hooks e o bus é a EXEC-004. Este crate só produz um
//! [`SpawnPlan`] e um [`StateDetector`].

mod adapter;
mod antigravity;
mod claude;
mod claude_guard;
mod codex;
mod commands;
mod detect;
mod error;
mod fixture;
mod generic;
mod hook;
mod kiro;
mod marker;
mod model;
mod oneshot;
mod plan;
mod sandbox;
mod spec;
mod trust;

pub use adapter::{Adapter, HookOutput, TrustEntry, VersionCheck};
pub use antigravity::{AGY_TESTED_VERSION, AntigravityAdapter};
pub use claude::{CLAUDE_TESTED_VERSION, ClaudeAdapter, ClaudeConversation, claude_conversation};
pub use claude_guard::{CLAUDE_READ_GUARD_EVENT, claude_read_guard};
pub use codex::{CODEX_TESTED_VERSION, CodexAdapter, codex_lead_uses_octryx_sandbox};
pub use detect::{Deduping, ScreenSignal, StateDetector};
pub use error::AdapterError;
pub use fixture::{replay, replay_path};
pub use generic::GenericAdapter;
pub use hook::{HookEvent, parse_hook};
pub use kiro::{KIRO_TESTED_VERSION, KiroAdapter};
pub use marker::{comment_marker_line, contents_have_marker, json_marker_field};
pub use model::{EffortOption, ModelOptions, profile_model_args};
pub use oneshot::{reviewer_error_message, reviewer_temporarily_unavailable};
pub use plan::{FileLocation, PlannedFile, SpawnPlan, cleanup, explicit_shell, materialize};
pub use sandbox::{
    GitWriteSet, LandlockRules, LeadGitDirs, PROTECTED_WORKTREE_PATHS, SandboxKind, SandboxPath,
    SandboxSpec, claude_json_state_regex, default_deny_read, expand_home_path,
    generate_landlock_rules, generate_profile, is_protected_worktree_path, resolve_deny_read,
};
pub use spec::{
    DEFAULT_APPROVAL_TIMEOUT_SECS, DEFAULT_MCP_TIMEOUT_SECS, PRE_EXEC_HOOK_TIMEOUT_SLACK_SECS,
    SessionSpec, approval_timeout_seconds, cli_hook_deadline_secs, pre_exec_hook_timeout_secs,
};

/// Identifica opções explícitas do usuário sem incluir o restante da linha de
/// comando no aviso. Não considera flags que o adapter injeta dentro do sandbox.
#[must_use]
pub fn reduced_protection(adapter: &str, args: &[String]) -> bool {
    if adapter == "codex" {
        return codex::explicit_full_access(args);
    }
    args.iter().enumerate().any(|(i, arg)| {
        let (key, value) = arg.split_once('=').unwrap_or((arg, ""));
        match (adapter, key) {
            ("claude-code" | "antigravity", "--dangerously-skip-permissions")
            | ("antigravity", "-dangerously-skip-permissions")
            | ("kiro", "--trust-all-tools") => !matches!(value, "false" | "0"),
            ("claude-code", "--permission-mode") => {
                value == "bypassPermissions"
                    || (arg == key && args.get(i + 1).is_some_and(|v| v == "bypassPermissions"))
            }
            _ => false,
        }
    })
}

#[test]
fn reduced_protection_checks_explicit_options_only() {
    for (adapter, flags, expected) in [
        ("codex", "--yolo", true),
        ("codex", "--dangerously-bypass-approvals-and-sandbox", true),
        ("codex", "--sandbox=danger-full-access", true),
        ("codex", "-c sandbox_mode='danger-full-access'", true),
        ("codex", "--sandbox workspace-write", false),
        ("claude-code", "--permission-mode bypassPermissions", true),
        ("claude-code", "--permission-mode=default", false),
        ("claude-code", "--dangerously-skip-permissions", true),
        ("antigravity", "-dangerously-skip-permissions=true", true),
        ("kiro", "--trust-all-tools", true),
        ("kiro", "--trust-all-tools=false", false),
        ("pty-generic", "--yolo", false),
    ] {
        let args: Vec<_> = flags.split_whitespace().map(str::to_string).collect();
        assert_eq!(reduced_protection(adapter, &args), expected, "{flags}");
    }
}

/// Credenciais de harnesses sem adapter próprio (Cursor e Grok), relativas ao `HOME`.
pub const GENERIC_HARNESS_CREDENTIAL_PATHS: &[&str] =
    &[".config/cursor/auth.json", ".grok/auth.json"];

/// Fonte única de todos os adapters dedicados conhecidos pelo Octryx.
fn all_adapters() -> [Box<dyn Adapter + Send + Sync>; 4] {
    [
        Box::new(ClaudeAdapter::new()),
        Box::new(CodexAdapter::new()),
        Box::new(AntigravityAdapter::new()),
        Box::new(KiroAdapter::new()),
    ]
}

/// Todas as credenciais de harness conhecidas, relativas ao `HOME` (EXEC-017, T8).
#[must_use]
pub fn all_harness_credential_paths() -> Vec<&'static str> {
    let mut paths = Vec::new();
    for adapter in all_adapters() {
        paths.extend_from_slice(adapter.credential_paths());
    }
    paths.extend_from_slice(GENERIC_HARNESS_CREDENTIAL_PATHS);
    paths
}

/// Adapter conhecido pelo id canônico ou alias (`claude`, `agy`, …).
///
/// `pty-generic` e ids desconhecidos devolvem `None`: o hook usa o padrão
/// (nada no stdout/stderr, código 0).
#[must_use]
pub fn adapter_for_harness(harness: &str) -> Option<Box<dyn Adapter + Send + Sync>> {
    match hook::normalize_harness(harness).as_str() {
        "claude-code" => Some(Box::new(ClaudeAdapter::new())),
        "codex" => Some(Box::new(CodexAdapter::new())),
        "antigravity" => Some(Box::new(AntigravityAdapter::new())),
        "kiro" => Some(Box::new(KiroAdapter::new())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::adapter_for_harness;

    #[test]
    fn adapter_for_harness_resolves_aliases() {
        assert_eq!(adapter_for_harness("claude").unwrap().id(), "claude-code");
        assert_eq!(adapter_for_harness("agy").unwrap().id(), "antigravity");
        assert_eq!(adapter_for_harness("codex").unwrap().id(), "codex");
        assert_eq!(adapter_for_harness("kiro").unwrap().id(), "kiro");
        assert!(adapter_for_harness("cursor").is_none());
        assert!(adapter_for_harness("desconhecido").is_none());
    }
}

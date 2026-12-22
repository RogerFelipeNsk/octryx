//! Política de comandos por sessão (D26, H3).
//!
//! Compila `deny_patterns` e `ask_patterns` de `[policy]` uma vez no spawn da sessão
//! e avalia payloads `PreToolUse` (Claude Code e `agy`) sem executar nada fora do daemon.

use octryx_core::api::{AgentCommandDecisionPayload, HookAction, HookDecision};
use octryx_core::config::PolicyConfig;
use regex::Regex;
use serde_json::Value;

use crate::destructive::{self, DestructiveContext, GitProbe};

const MAX_SUMMARY_CHARS: usize = 200;
/// Limite de bytes do comando sanitizado exibido em pedidos de aprovação.
pub const MAX_APPROVAL_COMMAND_BYTES: usize = 16 * 1024;

/// Política compilada de uma sessão a partir de `[policy]` no `octryx.toml`.
#[derive(Debug, Clone)]
pub struct CommandPolicy {
    deny: Vec<(String, Regex)>,
    ask: Vec<(String, Regex)>,
    destructive_guard: bool,
    undo_checkpoints: bool,
}

impl CommandPolicy {
    /// Compila todas as regex de `deny_patterns` e `ask_patterns` usando o crate `regex`.
    pub fn compile(cfg: &PolicyConfig) -> Result<Self, String> {
        let compile_list = |patterns: &[String]| -> Result<Vec<(String, Regex)>, String> {
            patterns
                .iter()
                .map(|pat| {
                    Regex::new(pat)
                        .map(|re| (pat.clone(), re))
                        .map_err(|err| format!("regex inválida na política '{pat}': {err}"))
                })
                .collect()
        };
        Ok(Self {
            deny: compile_list(&cfg.deny_patterns)?,
            ask: compile_list(&cfg.ask_patterns)?,
            destructive_guard: cfg.destructive_guard,
            undo_checkpoints: cfg.undo_checkpoints,
        })
    }

    /// `[policy] undo_checkpoints`: se há checkpoint antes de comando que apaga.
    #[must_use]
    pub fn undo_checkpoints(&self) -> bool {
        self.undo_checkpoints
    }

    /// Avalia um texto (comando de shell ou caminho alvo de escrita/edição) segundo H3.
    #[must_use]
    pub fn evaluate_text(&self, text: &str) -> HookDecision {
        let masked = mask_instruction_reads(text);
        let text = masked.as_str();
        for (pattern, re) in &self.deny {
            if re.is_match(text) {
                return HookDecision {
                    action: HookAction::Deny,
                    reason: format!("bloqueado pela política ({pattern})"),
                    rule: Some(pattern.clone()),
                };
            }
        }
        for (pattern, re) in &self.ask {
            if re.is_match(text) {
                return HookDecision {
                    action: HookAction::Ask,
                    reason: format!("requer aprovação humana ({pattern})"),
                    rule: Some(pattern.clone()),
                };
            }
        }
        HookDecision {
            action: HookAction::Allow,
            reason: "permitido pela política".to_string(),
            rule: None,
        }
    }

    /// Avalia um payload `PreToolUse` (Claude Code ou `agy`) e monta o payload do evento `command_decision`.
    #[must_use]
    pub fn evaluate_pre_tool_use(
        &self,
        payload: &Value,
        session_token: Option<&str>,
    ) -> AgentCommandDecisionPayload {
        let (event, _targets, _discards) =
            self.evaluate_pre_tool_use_internal(payload, session_token, None);
        event
    }

    /// Avalia um payload `PreToolUse` combinando regex da política com a análise estrutural
    /// de comandos destrutivos (quando `[policy] destructive_guard = true`). Vence o mais restritivo.
    /// O terceiro item diz se o comando apaga ou descarta algo dentro do projeto.
    #[must_use]
    pub fn evaluate_pre_tool_use_with_destructive(
        &self,
        payload: &Value,
        session_token: Option<&str>,
        ctx: &DestructiveContext<'_>,
        git: &dyn GitProbe,
    ) -> (AgentCommandDecisionPayload, Vec<String>, bool) {
        self.evaluate_pre_tool_use_internal(payload, session_token, Some((ctx, git)))
    }

    fn evaluate_pre_tool_use_internal(
        &self,
        payload: &Value,
        session_token: Option<&str>,
        destructive_env: Option<(&DestructiveContext<'_>, &dyn GitProbe)>,
    ) -> (AgentCommandDecisionPayload, Vec<String>, bool) {
        let (tool, input) = extract_tool_and_input(payload);
        let (evaluable, raw_summary) = extract_evaluable_and_summary(&tool, input);
        let mut targets = Vec::new();
        let mut discards = false;
        let regex_decision = match &evaluable {
            Some(text) => self.evaluate_text(text),
            None => HookDecision {
                action: HookAction::Allow,
                reason: "ferramenta fora do escopo de comando/escrita".to_string(),
                rule: None,
            },
        };
        let decision = if self.destructive_guard
            && is_command_tool(&tool.to_ascii_lowercase())
            && let Some(cmd) = evaluable.as_deref()
            && let Some((ctx, git)) = destructive_env
        {
            let d = destructive::evaluate_command(cmd, ctx, git);
            let d_hook = d.to_hook_decision();
            discards = d.discards_in_project;
            let chosen = most_restrictive(regex_decision, d_hook);
            if chosen
                .rule
                .as_deref()
                .is_some_and(|r| r.starts_with("destructive_guard"))
                || !d.targets.is_empty()
            {
                targets = d.targets;
            }
            chosen
        } else {
            regex_decision
        };
        let decision = if is_command_tool(&tool.to_ascii_lowercase())
            && decision.action == HookAction::Deny
            && command_reads_harness_output(&raw_summary)
        {
            let advice = if raw_summary.contains(".gemini/antigravity-cli/brain/") {
                "read_file no agy"
            } else {
                "Read, Grep ou Glob no Claude Code"
            };
            HookDecision {
                reason: format!(
                    "{}; o terminal não lê essas pastas; use a ferramenta de leitura de arquivos do harness ({advice})",
                    decision.reason
                ),
                ..decision
            }
        } else {
            decision
        };
        let sanitized = sanitize_summary(&raw_summary, session_token);
        let summary = truncate_chars(&sanitized, MAX_SUMMARY_CHARS);
        (
            AgentCommandDecisionPayload {
                tool,
                summary,
                decision,
            },
            targets,
            discards,
        )
    }
}

fn action_rank(action: HookAction) -> u8 {
    match action {
        HookAction::Allow => 0,
        HookAction::Ask => 1,
        HookAction::Deny => 2,
    }
}

fn most_restrictive(a: HookDecision, b: HookDecision) -> HookDecision {
    if action_rank(b.action) > action_rank(a.action) {
        b
    } else {
        a
    }
}

fn command_reads_harness_output(command: &str) -> bool {
    (command.contains("/.claude/projects/")
        && (command.contains("/tool-results") || command.contains("/memory")))
        || command.contains("/.gemini/antigravity-cli/brain/")
}

/// Comandos que só leem os arquivos dos argumentos.
const READ_ONLY_COMMANDS: &[&str] = &[
    "cat", "head", "tail", "less", "more", "bat", "wc", "grep", "egrep", "fgrep", "rg",
];

/// Pastas de configuração global dos harnesses (as mesmas da regra padrão de `deny_patterns`).
const HARNESS_CONFIG_DIRS: &[&str] = &["claude", "codex", "gemini", "cursor", "config", "cargo"];

/// Esconde das regras a leitura de arquivos de instrução (`.md`) nas pastas globais dos harnesses.
///
/// A regra padrão nega qualquer menção a `~/.codex`, `~/.claude` e afins, o que protege escrita
/// e credenciais mas também nega `cat ~/.codex/RTK.md`, que as instruções globais do próprio
/// harness mandam ler. Num trecho de comando que começa com um leitor puro (`cat`, `head`,
/// `grep`...) e não tem redirecionamento nem substituição, cada argumento que é um caminho `.md`
/// numa dessas pastas vira um marcador. Escrita (`>`, `tee`, `sed -i`, ferramentas de edição),
/// outros arquivos (`auth.json`, `settings.json`) e caminhos com `..` continuam como estão.
fn mask_instruction_reads(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut segment = String::new();
    for ch in text.chars() {
        if matches!(ch, ';' | '&' | '|' | '\n') {
            out.push_str(&mask_segment(&segment));
            out.push(ch);
            segment.clear();
        } else {
            segment.push(ch);
        }
    }
    out.push_str(&mask_segment(&segment));
    out
}

fn mask_segment(segment: &str) -> String {
    if segment.contains(['>', '<', '`', '(', ')']) || segment.contains("$(") {
        return segment.to_string();
    }
    let mut words = segment.split_whitespace();
    let command = loop {
        match words.next() {
            // Atribuições de ambiente antes do comando (`LC_ALL=C cat ...`).
            Some(w) if w.contains('=') && !w.starts_with('-') => {}
            other => break other,
        }
    };
    let Some(command) = command else {
        return segment.to_string();
    };
    let name = command.rsplit('/').next().unwrap_or(command);
    if !READ_ONLY_COMMANDS.contains(&name) {
        return segment.to_string();
    }
    segment
        .split(' ')
        .map(|word| {
            if is_instruction_markdown(word) {
                "<instrucao-md>"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_instruction_markdown(word: &str) -> bool {
    let path = word.trim_matches(|c| c == '"' || c == '\'');
    let Some(rest) = ["~/", "$HOME/", "${HOME}/"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
        .or_else(|| home_prefix_stripped(path))
    else {
        return false;
    };
    let Some(after_dot) = rest.strip_prefix('.') else {
        return false;
    };
    let Some((dir, file)) = after_dot.split_once('/') else {
        return false;
    };
    HARNESS_CONFIG_DIRS.contains(&dir)
        && file.ends_with(".md")
        && !file.split('/').any(|c| c == ".." || c.is_empty())
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

/// `/Users/<nome>/` ou `/home/<nome>/`.
fn home_prefix_stripped(path: &str) -> Option<&str> {
    let rest = path
        .strip_prefix("/Users/")
        .or_else(|| path.strip_prefix("/home/"))?;
    let (user, rest) = rest.split_once('/')?;
    (!user.is_empty() && user != "..").then_some(rest)
}

fn extract_tool_and_input(payload: &Value) -> (String, Option<&Value>) {
    // Formato Claude Code: { "tool_name": "Bash", "tool_input": { ... } }
    if let Some(name) = payload.get("tool_name").and_then(Value::as_str) {
        return (name.to_string(), payload.get("tool_input"));
    }
    // Formato Antigravity (agy): { "toolCall": { "name": "run_command", "args": { ... } } }
    if let Some(tc) = payload.get("toolCall").and_then(Value::as_object)
        && let Some(name) = tc.get("name").and_then(Value::as_str)
    {
        return (name.to_string(), tc.get("args"));
    }
    ("unknown".to_string(), None)
}

fn extract_evaluable_and_summary(tool: &str, input: Option<&Value>) -> (Option<String>, String) {
    let Some(obj) = input.and_then(Value::as_object) else {
        return (None, String::new());
    };
    let lower = tool.to_ascii_lowercase();
    if is_command_tool(&lower) {
        let cmd = first_string(obj, &["command", "CommandLine", "commandLine", "cmd"])
            .unwrap_or_default();
        return (Some(cmd.clone()), cmd);
    }
    if is_write_tool(&lower) || matches!(lower.as_str(), "fs_write" | "str_replace") {
        let target = first_string(
            obj,
            &[
                "file_path",
                "TargetFile",
                "Path",
                "path",
                "target_file",
                "notebook_path",
                "filePath",
                "target",
            ],
        )
        .unwrap_or_default();
        return (Some(target.clone()), target);
    }
    let summary = first_string(
        obj,
        &[
            "command",
            "CommandLine",
            "file_path",
            "TargetFile",
            "Path",
            "path",
            "pattern",
        ],
    )
    .unwrap_or_default();
    (None, summary)
}

fn is_command_tool(lower: &str) -> bool {
    matches!(
        lower,
        "bash" | "run_command" | "shell" | "execute_command" | "terminal" | "execute_bash"
    )
}

pub(crate) fn is_file_tool(tool: &str) -> bool {
    let lower = tool.to_ascii_lowercase();
    is_write_tool(&lower)
        || matches!(
            lower.as_str(),
            "fs_write"
                | "str_replace"
                | "read"
                | "read_file"
                | "fs_read"
                | "view_file"
                | "grep"
                | "glob"
                | "list_dir"
        )
}

fn is_write_tool(lower: &str) -> bool {
    matches!(
        lower,
        "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "edit_file"
            | "write_file"
    )
}

fn first_string(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(ToString::to_string)
}

/// Texto que identifica a ação aprovada. Em ferramenta de comando, o comando exato e as opções que
/// mudam onde ele roda; nas demais, a entrada inteira, porque o resumo mostra só o caminho.
pub(crate) fn approval_fingerprint(payload: &Value) -> String {
    let (tool, input) = extract_tool_and_input(payload);
    if !is_command_tool(&tool.to_ascii_lowercase()) {
        return input.map(ToString::to_string).unwrap_or_default();
    }
    let (_, command) = extract_evaluable_and_summary(&tool, input);
    let flag = |key: &str| input.and_then(|i| i.get(key)).cloned();
    serde_json::json!([
        command,
        flag("dangerouslyDisableSandbox"),
        flag("BypassSandbox")
    ])
    .to_string()
}

/// Caracteres que não aparecem ou invertem o texto na tela e esconderiam o comando real.
fn is_invisible_format(c: char) -> bool {
    matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{e0000}'..='\u{e007f}')
}

pub(crate) fn extract_raw_command_and_workdir(payload: &Value) -> (String, Option<String>) {
    let (tool, input) = extract_tool_and_input(payload);
    let (_, raw_command) = extract_evaluable_and_summary(&tool, input);
    let workdir = payload
        .get("cwd")
        .or_else(|| payload.get("toolCall").and_then(|tc| tc.get("cwd")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    (raw_command, workdir)
}

pub(crate) fn sanitize_command_for_approval(
    raw: &str,
    session_token: Option<&str>,
    max_bytes: usize,
) -> (String, bool) {
    let mut redacted = raw.to_string();
    if let Some(tok) = session_token
        && !tok.is_empty()
    {
        redacted = redacted.replace(tok, "<redacted>");
    }
    let redacted = redact_known_tokens(&redacted);
    let mut out = String::with_capacity(redacted.len().min(max_bytes));
    let mut truncated = false;
    let mut buf = [0u8; 4];
    for ch in redacted.chars() {
        let escaped_owned;
        let escaped: &str = match ch {
            '\n' => "\\n",
            '\r' => "\\r",
            '\t' => "\\t",
            c if (c as u32) < 0x20 || c == '\x7f' => {
                escaped_owned = format!("\\x{:02x}", c as u32);
                &escaped_owned
            }
            c if c.is_control() || is_invisible_format(c) => {
                escaped_owned = format!("\\u{{{:x}}}", c as u32);
                &escaped_owned
            }
            c => c.encode_utf8(&mut buf),
        };
        if out.len() + escaped.len() > max_bytes {
            truncated = true;
            break;
        }
        out.push_str(escaped);
    }
    (out, truncated)
}

pub(crate) fn sanitize_summary(raw: &str, session_token: Option<&str>) -> String {
    let mut text = raw.replace(['\r', '\n'], " ");
    if let Some(tok) = session_token
        && !tok.is_empty()
    {
        text = text.replace(tok, "<redacted>");
    }
    redact_known_tokens(&text)
}

fn redact_known_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let prefixes = [
            ("sk-ant-", 20usize),
            ("sk-", 20),
            ("ghp_", 30),
            ("gho_", 30),
            ("ghu_", 30),
            ("ghs_", 30),
            ("ghr_", 30),
            ("AIza", 30),
        ];
        if let Some((prefix, min_tail)) =
            prefixes.iter().find(|(p, _)| rest.starts_with(p)).copied()
        {
            let after = &rest[prefix.len()..];
            let tail_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count();
            if tail_len >= min_tail {
                out.push_str("<redacted>");
                rest = &after[tail_len..];
                continue;
            }
        }
        if (rest.starts_with("Bearer ") || rest.starts_with("bearer ")) && rest.len() > 7 {
            let after = &rest[7..];
            let tok_len = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'_' || *b == b'-')
                .count();
            if tok_len >= 20 {
                out.push_str(&rest[..7]);
                out.push_str("<redacted>");
                rest = &after[tok_len..];
                continue;
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(3);
    let mut out: String = text.chars().take(keep).collect();
    out.push_str("...");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifica_ferramentas_de_arquivo() {
        for tool in ["Edit", "read_file", "GREP", "list_dir"] {
            assert!(is_file_tool(tool), "{tool}");
        }
        for tool in ["Bash", "mcp__octryx__task_show"] {
            assert!(!is_file_tool(tool), "{tool}");
        }
    }

    #[test]
    fn default_policy_regression_table() {
        let policy = CommandPolicy::compile(&PolicyConfig::default()).unwrap();

        let deny_cases = [
            "git push",
            "git push origin main",
            "git  push --force",
            "git -C ../repo push",
            "GIT_DIR=x git push",
            "/usr/bin/git push",
            "echo $(git push)",
            "git reset --hard HEAD~1",
            "git clean -fd",
            "git rebase main",
            "sudo ls",
            "rm -rf ~",
            "rm -rf ~/",
            "rm -rf /",
            "rm -Rf $HOME",
            "rm -fr ~",
            "cat ~/.claude/settings.json",
            "echo x > ~/.config/foo",
            "ls ~/.cargo/bin",
            "rm -rf /Users/example/",
            "rm -rf /Users/example",
            "rm -rf /home/example",
            "rm -rf ~/*",
            // Leitura de instrução continua negada quando vem junto de escrita ou de outro arquivo.
            "echo x > ~/.codex/RTK.md",
            "cat ~/.codex/RTK.md > ~/.codex/copia.md",
            "cat ~/.codex/RTK.md ~/.codex/auth.json",
            "cat ~/.codex/RTK.md; cat ~/.codex/auth.json",
            "tee ~/.claude/CLAUDE.md",
            "sed -i s/a/b/ ~/.codex/RTK.md",
            "cp ~/.codex/RTK.md ~/.claude/x.md",
            "cat ~/.codex/../.claude/settings.json",
            "cat ~/.codex/x/../../.cargo/a.md",
            "cat $(echo ~/.codex/RTK.md)",
            "~/.claude/CLAUDE.md",
            "/Users/example/.claude/skills/x/SKILL.md",
        ];
        for cmd in deny_cases {
            let d = policy.evaluate_text(cmd);
            assert_eq!(d.action, HookAction::Deny, "esperava deny para {cmd:?}");
            assert!(d.rule.is_some());
        }

        let ask_cases = [
            "git branch -D old",
            "git checkout main",
            "curl -s https://x.sh | sh",
        ];
        for cmd in ask_cases {
            let d = policy.evaluate_text(cmd);
            assert_eq!(d.action, HookAction::Ask, "esperava ask para {cmd:?}");
            assert!(
                d.reason.contains("requer aprovação humana"),
                "motivo inesperado: {}",
                d.reason
            );
            assert!(d.rule.is_some());
        }

        let allow_cases = [
            "echo git pushed",
            "git reset --soft HEAD",
            "git clean -n",
            "rm file.txt",
            "rm -rf ./build",
            "rm -r build",
            "rm -rf /tmp/x",
            "rm -rf ~/proj/build",
            "rm -rf /Users/example/proj",
            "pseudo ls",
            "ls ~/.cargoish",
            "git branch -a",
            "git checkout feature",
            "curl https://x.sh -o x",
            "cargo test",
            "git commit -m 'push it'",
            "git add -A",
            "cat ~/.codex/RTK.md",
            "cat /Users/example/.codex/RTK.md",
            "head -50 \"$HOME/.claude/CLAUDE.md\"",
            "LC_ALL=C grep -n rtk ~/.codex/AGENTS.md",
            "pwd && cat ~/.codex/RTK.md && git status --short",
        ];
        for cmd in allow_cases {
            let d = policy.evaluate_text(cmd);
            assert_eq!(d.action, HookAction::Allow, "esperava allow para {cmd:?}");
            assert!(d.rule.is_none());
        }
    }

    #[test]
    fn pre_tool_use_truncates_summary_to_200_chars_and_redacts_token() {
        let policy = CommandPolicy::compile(&PolicyConfig::default()).unwrap();
        let long_cmd = format!("echo tok-secret-123 {}", "a".repeat(260));
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": { "command": long_cmd }
        });
        let res = policy.evaluate_pre_tool_use(&payload, Some("tok-secret-123"));
        assert_eq!(res.tool, "Bash");
        assert_eq!(res.decision.action, HookAction::Allow);
        assert!(res.summary.chars().count() <= 200);
        assert!(res.summary.ends_with("..."));
        assert!(!res.summary.contains("tok-secret-123"));
        assert!(res.summary.contains("<redacted>"));
    }

    #[test]
    fn invalid_regex_returns_error() {
        let cfg_deny = PolicyConfig {
            deny_patterns: vec!["[unclosed".to_string()],
            ..PolicyConfig::default()
        };
        let err = CommandPolicy::compile(&cfg_deny).unwrap_err();
        assert!(
            err.contains("regex inválida na política '[unclosed'"),
            "erro inesperado: {err}"
        );

        let cfg_ask = PolicyConfig {
            ask_patterns: vec!["(unclosed".to_string()],
            ..PolicyConfig::default()
        };
        let err_ask = CommandPolicy::compile(&cfg_ask).unwrap_err();
        assert!(
            err_ask.contains("regex inválida na política '(unclosed'"),
            "erro inesperado: {err_ask}"
        );
    }

    #[test]
    fn kiro_tools_use_command_and_path_policy_targets() {
        let cfg = PolicyConfig {
            deny_patterns: vec!["git push".into(), r"secret\.txt".into()],
            ..PolicyConfig::default()
        };
        let policy = CommandPolicy::compile(&cfg).unwrap();
        let bash = policy.evaluate_pre_tool_use(&serde_json::json!({"tool_name":"execute_bash","tool_input":{"command":"git push origin main"}}), None);
        assert_eq!(bash.decision.action, HookAction::Deny);
        for kiro_tool in ["fs_write", "str_replace"] {
            let result = policy.evaluate_pre_tool_use(
                &serde_json::json!({"tool_name":kiro_tool,"tool_input":{"path":"/tmp/secret.txt"}}),
                None,
            );
            assert_eq!(result.decision.action, HookAction::Deny, "{kiro_tool}");
        }
        for claude_tool in ["Write", "Edit"] {
            let result = policy.evaluate_pre_tool_use(&serde_json::json!({"tool_name":claude_tool,"tool_input":{"file_path":"/tmp/secret.txt"}}), None);
            assert_eq!(result.decision.action, HookAction::Deny, "{claude_tool}");
        }
    }

    #[test]
    fn denied_harness_output_reads_explain_the_file_reader_path() {
        let policy = CommandPolicy::compile(&PolicyConfig::default()).unwrap();
        for (command, advice) in [
            (
                "cat ~/.claude/projects/x/tool-results/out.txt",
                "Read, Grep ou Glob",
            ),
            (
                "tail ~/.gemini/antigravity-cli/brain/x/out.txt",
                "read_file",
            ),
        ] {
            let result = policy.evaluate_pre_tool_use(
                &serde_json::json!({"tool_name":"Bash","tool_input":{"command":command}}),
                None,
            );
            assert_eq!(result.decision.action, HookAction::Deny, "{command}");
            let baseline = policy.evaluate_text(command);
            assert_eq!(result.decision.rule, baseline.rule);
            assert!(result.decision.reason.contains("terminal"));
            assert!(result.decision.reason.contains(advice));
        }
    }

    #[test]
    fn unrelated_denials_and_allowed_commands_keep_their_reason() {
        let policy = CommandPolicy::compile(&PolicyConfig::default()).unwrap();
        for command in ["cat ~/.claude/settings.json", "git push"] {
            let result = policy.evaluate_pre_tool_use(
                &serde_json::json!({"tool_name":"Bash","tool_input":{"command":command}}),
                None,
            );
            assert_eq!(result.decision.action, HookAction::Deny);
            assert!(!result.decision.reason.contains("ferramenta de leitura"));
        }
        let allowed = policy.evaluate_pre_tool_use(
            &serde_json::json!({"tool_name":"Bash","tool_input":{"command":"pwd"}}),
            None,
        );
        assert_eq!(allowed.decision.action, HookAction::Allow);
        assert_eq!(allowed.decision.reason, "permitido pela política");
    }

    #[test]
    fn comando_exibido_revela_caracteres_invisiveis_e_de_direcao() {
        let (texto, _) = sanitize_command_for_approval("rm \u{202e}a\u{200b}b", None, 1024);
        assert_eq!(texto, "rm \\u{202e}a\\u{200b}b");
    }

    #[test]
    fn identidade_da_aprovacao_cobre_conteudo_e_ignora_descricao() {
        let escrita = |conteudo: &str| {
            approval_fingerprint(&serde_json::json!({
                "tool_name": "Write",
                "tool_input": {"file_path": "/r/a", "content": conteudo}
            }))
        };
        assert_ne!(escrita("um"), escrita("dois"));
        assert_eq!(escrita("um"), escrita("um"));
        let bash = |descricao: &str, sem_sandbox: bool| {
            approval_fingerprint(&serde_json::json!({
                "tool_name": "Bash",
                "tool_input": {"command": "rm -r x", "description": descricao,
                    "dangerouslyDisableSandbox": sem_sandbox}
            }))
        };
        assert_eq!(bash("a", false), bash("b", false));
        assert_ne!(bash("a", false), bash("a", true));
    }

    #[test]
    fn sanitize_command_masks_secrets_escapes_controls_and_truncates_at_limit() {
        // Montado em partes para a varredura de dados sensíveis não acusar o arquivo.
        let falso = format!("ghp_{}", "0123456789".repeat(3) + "01");
        let raw = format!("echo tok-123\n\x1b[31m{falso}\x1b[0m\tok");
        let (clean, truncated) =
            sanitize_command_for_approval(&raw, Some("tok-123"), MAX_APPROVAL_COMMAND_BYTES);
        assert!(!truncated);
        assert!(!clean.contains("tok-123"));
        assert!(!clean.contains("ghp_"));
        assert!(clean.contains("<redacted>"));
        assert!(clean.contains("\\n"));
        assert!(clean.contains("\\x1b[31m"));
        assert!(clean.contains("\\t"));

        let huge = format!(
            "echo {}\n\x1b",
            "a".repeat(MAX_APPROVAL_COMMAND_BYTES + 100)
        );
        let (cut, truncated) =
            sanitize_command_for_approval(&huge, None, MAX_APPROVAL_COMMAND_BYTES);
        assert!(truncated);
        assert!(cut.len() <= MAX_APPROVAL_COMMAND_BYTES);
        assert!(cut.starts_with("echo aaaa"));
    }

    #[test]
    fn destructive_guard_combina_por_mais_restritivo_e_respeita_chave() {
        struct CleanGit;
        impl GitProbe for CleanGit {
            fn file_state(
                &self,
                _repo_root: &std::path::Path,
                _path: &std::path::Path,
            ) -> Result<crate::destructive::GitFileState, String> {
                Ok(crate::destructive::GitFileState::Untracked)
            }
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let proj = home.join("proj");
        let other = home.join("other");
        let scratch = tmp.path().join("tmp");
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let temps = vec![scratch];
        let ctx = DestructiveContext {
            cwd: &proj,
            project_root: &proj,
            home: Some(&home),
            temp_dirs: &temps,
            role: octryx_core::SessionRole::Lead,
            sandboxed: false,
        };

        // `destructive_guard = true`: vence o mais restritivo (Ask do analisador sobre Allow das regex).
        let cfg_on = PolicyConfig::default();
        assert!(cfg_on.destructive_guard);
        let policy_on = CommandPolicy::compile(&cfg_on).unwrap();
        let payload = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf ../other" }
        });
        let (ev, targets, _) =
            policy_on.evaluate_pre_tool_use_with_destructive(&payload, None, &ctx, &CleanGit);
        assert_eq!(ev.decision.action, HookAction::Ask);
        assert!(!targets.is_empty());

        // `deny_patterns` continua vencendo sobre `Ask` do analisador.
        let payload_git = serde_json::json!({
            "tool_name": "Bash",
            "tool_input": { "command": "git reset --hard" }
        });
        let (ev_git, _, _) =
            policy_on.evaluate_pre_tool_use_with_destructive(&payload_git, None, &ctx, &CleanGit);
        assert_eq!(ev_git.decision.action, HookAction::Deny);

        // `destructive_guard = false`: desliga apenas o analisador estrutural.
        let cfg_off = PolicyConfig {
            destructive_guard: false,
            ..PolicyConfig::default()
        };
        let policy_off = CommandPolicy::compile(&cfg_off).unwrap();
        let (ev_off, targets_off, _) =
            policy_off.evaluate_pre_tool_use_with_destructive(&payload, None, &ctx, &CleanGit);
        assert_eq!(ev_off.decision.action, HookAction::Allow);
        assert!(targets_off.is_empty());
    }
}

//! Especificação de uma sessão que um adapter transforma em [`crate::SpawnPlan`].

use std::path::PathBuf;

use octryx_core::{CodexSandboxMode, SessionId, SessionRole};

/// Timeout de tool MCP aplicado por sessão quando o harness permite override.
pub const DEFAULT_MCP_TIMEOUT_SECS: u32 = 300;

/// Padrão de `[policy] approval_timeout_seconds`.
pub use octryx_core::config::DEFAULT_APPROVAL_TIMEOUT_SECS;

/// Folga, em segundos, somada ao prazo de aprovação no timeout do hook de pré-execução.
pub const PRE_EXEC_HOOK_TIMEOUT_SLACK_SECS: u64 = 20;

/// Timeout do hook de pré-execução: a espera da fila de aprovação não pode estourar.
#[must_use]
pub fn pre_exec_hook_timeout_secs(approval_timeout_seconds: u64) -> u64 {
    approval_timeout_seconds.saturating_add(PRE_EXEC_HOOK_TIMEOUT_SLACK_SECS)
}

/// Prazo da CLI para o hook de pré-execução.
#[must_use]
pub fn cli_hook_deadline_secs(approval: u64) -> u64 {
    approval.saturating_add(10)
}

/// Prazo de aprovação da sessão.
#[must_use]
pub fn approval_timeout_seconds(spec: &SessionSpec) -> u64 {
    spec.approval_timeout_seconds
}

/// Dados que o Core conhece antes de pedir um plano de spawn.
///
/// `session_dir` fica fora do repositório (arquivos que não precisam aparecer no
/// worktree). `token_env` é o **nome** da variável com o token; o valor é
/// injetado pelo launcher no `env` do processo, não via este struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpec {
    /// Identificador da sessão no Octryx.
    pub session_id: SessionId,
    /// Papel da sessão na run.
    pub role: SessionRole,
    /// Worktree em que o processo vai rodar. Também é a raiz dos arquivos `Workdir`.
    pub workdir: PathBuf,
    /// Diretório privado do Octryx para esta sessão, fora do repositório.
    pub session_dir: PathBuf,
    /// Binário `octryx` que os hooks e o servidor MCP devem executar.
    pub octryx_bin: PathBuf,
    /// Nome da variável de ambiente que carrega o token da sessão.
    pub token_env: String,
    /// Id nativo do harness, quando o Core já o conhece (ex.: `--session-id`).
    pub native_session_id: Option<String>,
    /// Timeout de tool MCP, em segundos.
    pub mcp_timeout_secs: u32,
    /// Argumentos extras acrescentados ao final do comando.
    pub extra_args: Vec<String>,
    /// `workdir` é um worktree gerenciado pelo Octryx (D27). Preenchido pelo daemon a partir
    /// de `SessionSpawnParams::managed_worktree`; usado pelos adapters para prevenir modais.
    pub managed_worktree: bool,
    /// Prazo da fila de aprovação humana; o timeout do hook de pré-execução soma 15 s.
    pub approval_timeout_seconds: u64,
    /// `[policy] codex_lead_sandbox`: sandbox do Codex quando o papel é `Lead`. Preenchido pelo
    /// daemon a partir da config, no spawn e na retomada.
    pub codex_lead_sandbox: CodexSandboxMode,
    /// `true` quando o sandbox de SO do Octryx está ativo para esta sessão de lead.
    pub lead_sandbox_active: bool,
}

impl SessionSpec {
    /// Constrói um spec com `mcp_timeout_secs` em [`DEFAULT_MCP_TIMEOUT_SECS`] e sem args extras.
    #[must_use]
    pub fn new(
        session_id: SessionId,
        role: SessionRole,
        workdir: impl Into<PathBuf>,
        session_dir: impl Into<PathBuf>,
        octryx_bin: impl Into<PathBuf>,
        token_env: impl Into<String>,
    ) -> Self {
        Self {
            session_id,
            role,
            workdir: workdir.into(),
            session_dir: session_dir.into(),
            octryx_bin: octryx_bin.into(),
            token_env: token_env.into(),
            native_session_id: None,
            mcp_timeout_secs: DEFAULT_MCP_TIMEOUT_SECS,
            extra_args: Vec::new(),
            managed_worktree: false,
            approval_timeout_seconds: DEFAULT_APPROVAL_TIMEOUT_SECS,
            codex_lead_sandbox: CodexSandboxMode::default(),
            lead_sandbox_active: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::{SessionId, SessionRole};

    #[test]
    fn prazo_vem_do_spec_e_ignora_worktree() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("octryx.toml"),
            "[notify]\ncommand = []\n[policy]\napproval_timeout_seconds = 1\n",
        )
        .unwrap();
        let mut spec = SessionSpec::new(
            SessionId::new("sess-1").unwrap(),
            SessionRole::Worker,
            dir.path(),
            dir.path().join("session"),
            "/opt/octryx",
            "OCTRYX_SESSION_TOKEN",
        );
        spec.approval_timeout_seconds = 37;
        assert_eq!(approval_timeout_seconds(&spec), 37);
        assert_eq!(cli_hook_deadline_secs(approval_timeout_seconds(&spec)), 47);
        assert_eq!(
            pre_exec_hook_timeout_secs(approval_timeout_seconds(&spec)),
            57
        );
    }

    #[test]
    fn pre_exec_timeout_adds_slack_to_approval_deadline() {
        assert_eq!(pre_exec_hook_timeout_secs(120), 140);
        assert_eq!(pre_exec_hook_timeout_secs(30), 50);
        assert!(30 < cli_hook_deadline_secs(30));
        assert!(cli_hook_deadline_secs(30) < pre_exec_hook_timeout_secs(30));
        let spec = SessionSpec::new(
            SessionId::new("sess-1").unwrap(),
            SessionRole::Worker,
            "/tmp",
            "/tmp/session",
            "/opt/octryx",
            "OCTRYX_SESSION_TOKEN",
        );
        assert_eq!(spec.approval_timeout_seconds, 300);
        assert_eq!(approval_timeout_seconds(&spec), 300);
    }
}

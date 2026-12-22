//! Checks determinísticos do Octryx (Fase 4a): comandos da task com timeout, validação de
//! `allowed_paths`, varredura de segredos e dados pessoais (D19), hash de diff e assinatura
//! de falha (§14). Princípio 4: determinístico antes de LLM.

pub mod error;
pub mod hash;
pub mod runner;
pub mod scope;
pub mod sensitive;

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use octryx_core::api::{CheckResult, TaskChecksPayload};
use octryx_core::config::ChecksConfig;

pub use error::ChecksError;
pub use hash::{
    compute_diff_hash, failure_signature, hash_normalized_diff, normalize_failure_line,
    validate_git_ref,
};
pub use runner::{
    CommandWrapper, run_command_with_timeout, run_command_with_timeout_and_pgids,
    run_command_with_timeout_cancellable, run_command_with_timeout_cancellable_and_wrapper,
};
pub use scope::{changed_files, validate_scope};
pub use sensitive::{sanitize_text, scan_sensitive_files};

/// Parâmetros de entrada para executar os checks determinísticos de uma rodada (J3).
#[derive(Debug, Clone)]
pub struct ChecksRequest {
    /// Diretório do worktree onde os comandos e o git rodam.
    pub workdir: PathBuf,
    /// Referência base da task (`Task::base_ref`).
    pub base_ref: String,
    /// Commit entregue nesta rodada.
    pub commit: String,
    /// Rodada atual da task.
    pub round: u32,
    /// Padrões glob de caminhos permitidos (`Task::allowed_paths`).
    pub allowed_paths: Vec<String>,
    /// Comandos de check da task (`Task::checks`).
    pub commands: Vec<String>,
    /// Configuração `[checks]`.
    pub config: ChecksConfig,
}

/// Resultado consolidado da etapa de checks determinísticos (J3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksOutcome {
    /// `true` quando escopo, varredura sensível e todos os comandos passaram.
    pub passed: bool,
    /// Payload pronto para `tasks.<id>.checks.passed` ou `tasks.<id>.checks.failed`.
    pub payload: TaskChecksPayload,
}

/// Executa a bateria determinística na ordem da decisão J3:
/// 1. `diff_hash` (`git diff base..commit` normalizado)
/// 2. Escopo (`git diff --name-only base..commit` contra `allowed_paths`)
/// 3. Varredura sensível nos arquivos alterados (D19)
/// 4. Comandos de `checks` com timeout
///
/// Qualquer falha interrompe imediatamente as etapas seguintes e preenche `failure_signature`.
pub fn run_checks(req: &ChecksRequest) -> Result<ChecksOutcome, ChecksError> {
    run_checks_with_pgids(req, None)
}

/// Variante de [`run_checks`] que registra PGIDs ativos para cancelamento externo (ex.: pausa de run).
pub fn run_checks_with_pgids(
    req: &ChecksRequest,
    active_pgids: Option<&Mutex<Vec<u32>>>,
) -> Result<ChecksOutcome, ChecksError> {
    run_checks_cancellable(req, active_pgids, None)
}

/// Variante cancelável de [`run_checks`] com `active_pgids` e `cancel`.
pub fn run_checks_cancellable(
    req: &ChecksRequest,
    active_pgids: Option<&Mutex<Vec<u32>>>,
    cancel: Option<&AtomicBool>,
) -> Result<ChecksOutcome, ChecksError> {
    run_checks_cancellable_with_wrapper(req, active_pgids, cancel, None)
}

/// Variante de [`run_checks_cancellable`] que executa cada comando com um wrapper opcional.
pub fn run_checks_cancellable_with_wrapper(
    req: &ChecksRequest,
    active_pgids: Option<&Mutex<Vec<u32>>>,
    cancel: Option<&AtomicBool>,
    wrapper: Option<&runner::CommandWrapper>,
) -> Result<ChecksOutcome, ChecksError> {
    let diff_hash = compute_diff_hash(&req.workdir, &req.base_ref, &req.commit)?;
    let files = changed_files(&req.workdir, &req.base_ref, &req.commit)?;

    let scope_violations = validate_scope(&files, &req.allowed_paths)?;
    if !scope_violations.is_empty() {
        let sig = failure_signature("scope", &scope_violations.join("\n"));
        return Ok(ChecksOutcome {
            passed: false,
            payload: TaskChecksPayload {
                round: req.round,
                commit: req.commit.clone(),
                results: Vec::new(),
                scope_violations,
                sensitive_findings: Vec::new(),
                diff_hash,
                failure_signature: Some(sig),
            },
        });
    }

    let sensitive_findings = if req.config.sensitive_scan {
        scan_sensitive_files(&req.workdir, &files)?
    } else {
        Vec::new()
    };
    if !sensitive_findings.is_empty() {
        let sig = failure_signature("sensitive_scan", &sensitive_findings.join("\n"));
        return Ok(ChecksOutcome {
            passed: false,
            payload: TaskChecksPayload {
                round: req.round,
                commit: req.commit.clone(),
                results: Vec::new(),
                scope_violations: Vec::new(),
                sensitive_findings,
                diff_hash,
                failure_signature: Some(sig),
            },
        });
    }

    let timeout = Duration::from_secs(u64::from(req.config.timeout_seconds.max(1)));
    let tail_lines = usize::try_from(req.config.output_tail_lines).unwrap_or(usize::MAX);
    let mut results: Vec<CheckResult> = Vec::with_capacity(req.commands.len());

    for command in &req.commands {
        let res = run_command_with_timeout_cancellable_and_wrapper(
            &req.workdir,
            command,
            timeout,
            tail_lines,
            active_pgids,
            cancel,
            wrapper,
        )?;
        let passed = res.ok;
        let detail = if res.timed_out {
            format!("timeout after {}s\n{}", timeout.as_secs(), res.output_tail)
        } else {
            res.output_tail.clone()
        };
        results.push(res);

        if !passed {
            let sig = failure_signature(command, &detail);
            return Ok(ChecksOutcome {
                passed: false,
                payload: TaskChecksPayload {
                    round: req.round,
                    commit: req.commit.clone(),
                    results,
                    scope_violations: Vec::new(),
                    sensitive_findings: Vec::new(),
                    diff_hash,
                    failure_signature: Some(sig),
                },
            });
        }
    }

    Ok(ChecksOutcome {
        passed: true,
        payload: TaskChecksPayload {
            round: req.round,
            commit: req.commit.clone(),
            results,
            scope_violations: Vec::new(),
            sensitive_findings: Vec::new(),
            diff_hash,
            failure_signature: None,
        },
    })
}

//! Checks cadastrados e deploys aprovados por humano para funções de fluxo.
//! O agente escolhe apenas o nome do check ou o SHA; argv, ambiente e diretório
//! vêm da configuração global e do daemon. Nenhum comando passa por shell.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use octryx_core::api::AgentFlowParams;
use octryx_core::config::FunctionConfig;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::sessions::{SessionEntry, SessionError, SessionService};

const CHECK_TIMEOUT: Duration = Duration::from_secs(600);
const DEPLOY_APPROVAL_WAIT: Duration = Duration::from_secs(600);
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(1800);

fn denied() -> SessionError {
    SessionError::Forbidden("operação fora da função autorizada".into())
}

fn invalid(message: &str) -> SessionError {
    SessionError::InvalidParams(message.into())
}

/// Ação já validada contra a política da função.
#[derive(Debug, PartialEq, Eq)]
enum Plan {
    Check {
        name: String,
        argv: Vec<String>,
    },
    Deploy {
        environment: &'static str,
        sha: String,
        argv: Vec<String>,
    },
}

fn full_sha(value: &str) -> Option<String> {
    (value.len() == 40 && value.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn registered_argv(config: &FunctionConfig, key: &str) -> Result<Vec<String>, SessionError> {
    let argv = config.commands.get(key).ok_or_else(denied)?;
    if argv.first().is_none_or(|exe| !Path::new(exe).is_absolute())
        || argv.iter().any(|a| a.contains('\0'))
    {
        return Err(denied());
    }
    Ok(argv.clone())
}

/// Decide, sem efeitos, o que a chamada pode executar.
fn plan(config: &FunctionConfig, p: &AgentFlowParams) -> Result<Plan, SessionError> {
    match p.action.as_str() {
        "checks.run" => {
            if p.target.is_some() || p.message.is_some() || p.task_id.is_some() {
                return Err(invalid("checks.run aceita somente o campo check"));
            }
            let name = p.check.as_deref().ok_or_else(|| invalid("informe check"))?;
            if !config.permits("checks.run") || !config.checks.iter().any(|c| c == name) {
                return Err(denied());
            }
            Ok(Plan::Check {
                name: name.into(),
                argv: registered_argv(config, name)?,
            })
        }
        action @ ("deploy.staging" | "deploy.production") => {
            if p.check.is_some() || p.message.is_some() || p.task_id.is_some() {
                return Err(invalid("deploy aceita somente o campo target"));
            }
            // Deploy nunca é liberado por `allow`: só a fila humana decide.
            if !config.ask.iter().any(|a| a == action) || config.allow.iter().any(|a| a == action) {
                return Err(denied());
            }
            let sha = p
                .target
                .as_deref()
                .and_then(full_sha)
                .ok_or_else(|| invalid("informe target com SHA completo de 40 caracteres"))?;
            Ok(Plan::Deploy {
                environment: if action == "deploy.staging" {
                    "staging"
                } else {
                    "production"
                },
                sha,
                argv: registered_argv(config, action)?,
            })
        }
        _ => Err(invalid("ação de fluxo desconhecida")),
    }
}

/// Programa e argumentos finais: prefixo do sandbox seguido do argv imutável.
fn wrapped_argv(program: &Path, prefix: &[String], argv: &[String]) -> (PathBuf, Vec<String>) {
    let mut args = prefix.to_vec();
    args.extend(argv.iter().cloned());
    (program.to_path_buf(), args)
}

/// Pausa da run ou saída da sessão revogam pedidos pendentes.
async fn revoked(service: &SessionService, entry: &SessionEntry) {
    loop {
        if entry.is_exited() || service.is_run_pausing_or_paused(entry.run_id.as_ref()) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Executa um comando sem logs, devolvendo o código de saída (`None` em timeout ou sinal).
async fn run_quiet(mut cmd: Command, limit: Duration) -> Result<Option<i32>, std::io::Error> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .process_group(0);
    let mut child = cmd.spawn()?;
    match tokio::time::timeout(limit, child.wait()).await {
        Ok(status) => Ok(status?.code()),
        Err(_) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            Ok(None)
        }
    }
}

impl SessionService {
    pub(crate) async fn run_flow_check(
        &self,
        entry: &Arc<crate::sessions::SessionEntry>,
        p: &octryx_core::api::AgentFlowParams,
    ) -> Result<serde_json::Value, SessionError> {
        let config = entry.function_config().ok_or_else(denied)?;
        let plan = plan(config, p)?;
        let permit = entry
            .flow_busy
            .clone()
            .try_acquire_owned()
            .map_err(|_| invalid("já há uma operação de fluxo em andamento"))?;
        match plan {
            Plan::Check { name, argv } => {
                // O guard do sandbox precisa viver até o fim da execução.
                let sandbox = crate::cycle::workflow_checks_sandbox(self, entry)
                    .await
                    .map_err(SessionError::Guardrail)?;
                let wrapper = &sandbox.wrapper;
                let (program, args) = wrapped_argv(&wrapper.program, &wrapper.args, &argv);
                let mut cmd = Command::new(program);
                cmd.args(args)
                    .env_clear()
                    .envs(&wrapper.env)
                    .current_dir(&entry.spec.workdir);
                let started = Instant::now();
                let code = run_quiet(cmd, CHECK_TIMEOUT)
                    .await
                    .map_err(|_| SessionError::Guardrail("check não pôde ser iniciado".into()))?;
                drop(sandbox);
                drop(permit);
                Ok(json!({
                    "check": name,
                    "passed": code == Some(0),
                    "exit_code": code,
                    "timed_out": code.is_none(),
                    "duration_ms": started.elapsed().as_millis() as u64,
                }))
            }
            Plan::Deploy {
                environment,
                sha,
                argv,
            } => {
                self.start_deploy(entry, &p.action, environment, sha, argv, permit)
                    .await
            }
        }
    }

    async fn start_deploy(
        &self,
        entry: &Arc<SessionEntry>,
        action: &str,
        environment: &'static str,
        sha: String,
        argv: Vec<String>,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Result<Value, SessionError> {
        self.verify_flow_target(entry, &sha).await?;
        let (id, rx) = self
            .request_deploy(entry, action, sha.clone())
            .await?
            .ok_or_else(denied)?;
        let service = self.clone();
        let entry = Arc::clone(entry);
        let approval_id = id.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let choice = tokio::select! {
                _ = revoked(&service, &entry) => None,
                answer = tokio::time::timeout(DEPLOY_APPROVAL_WAIT, rx) => answer.ok().and_then(Result::ok),
            };
            let Some(choice) = choice else {
                service.cancel_deploy(&id).await;
                if !entry.is_exited() {
                    service
                        .publish_runtime_message(
                            &entry.id,
                            None,
                            format!("Deploy {id} expirou ou foi revogado sem execução."),
                        )
                        .await;
                }
                return;
            };
            if entry.is_exited() || choice.decided_by != "human" {
                return;
            }
            let say = |text: String| {
                let service = service.clone();
                let entry = Arc::clone(&entry);
                async move { service.publish_runtime_message(&entry.id, None, text).await }
            };
            if !choice.approved {
                say(format!("Deploy {id} · operação negada.")).await;
                return;
            }
            if service.is_run_pausing_or_paused(entry.run_id.as_ref())
                || service.verify_flow_target(&entry, &sha).await.is_err()
            {
                say(format!(
                    "Deploy {id} · operação cancelada. Confira o SHA, os checks e a revisão."
                ))
                .await;
                return;
            }
            // Comando humano confiável: fora do checkout, sem ambiente herdado e sem shell.
            let Ok(dir) = tempfile::tempdir() else {
                say(format!(
                    "Deploy {id} · não executado: sem diretório temporário."
                ))
                .await;
                return;
            };
            let mut cmd = Command::new(&argv[0]);
            cmd.args(&argv[1..])
                .env_clear()
                .env("OCTRYX_TARGET_SHA", &sha)
                .env("OCTRYX_ENVIRONMENT", environment)
                .current_dir(dir.path());
            let text = match run_quiet(cmd, DEPLOY_TIMEOUT).await {
                Ok(Some(0)) => format!("Deploy {id} · {environment} concluído para {sha}."),
                Ok(Some(code)) => format!("Deploy {id} · {environment} falhou (código {code})."),
                Ok(None) => format!("Deploy {id} · {environment} excedeu o tempo limite."),
                Err(_) => format!("Deploy {id} · {environment} não pôde ser iniciado."),
            };
            drop(dir);
            say(text).await;
        });
        Ok(json!({"approval_id": approval_id, "status": "pending"}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn params(action: &str) -> AgentFlowParams {
        AgentFlowParams {
            token: "Bearer teste".into(),
            action: action.into(),
            task_id: None,
            message: None,
            target: None,
            check: None,
        }
    }

    fn config() -> FunctionConfig {
        let mut c = FunctionConfig {
            profile: "p".into(),
            allow: vec!["checks.run".into()],
            ask: vec!["deploy.staging".into()],
            checks: vec!["unit".into()],
            ..Default::default()
        };
        c.commands
            .insert("unit".into(), vec!["/usr/bin/true".into(), "--x".into()]);
        c.commands
            .insert("deploy.staging".into(), vec!["/opt/deploy".into()]);
        c
    }

    #[test]
    fn check_usa_argv_cadastrado() {
        let mut p = params("checks.run");
        p.check = Some("unit".into());
        assert_eq!(
            plan(&config(), &p).unwrap(),
            Plan::Check {
                name: "unit".into(),
                argv: vec!["/usr/bin/true".into(), "--x".into()]
            }
        );
    }

    #[test]
    fn check_recusa_nao_cadastrado_e_campos_extras() {
        let c = config();
        let mut p = params("checks.run");
        p.check = Some("outro".into());
        assert!(plan(&c, &p).is_err());
        p.check = Some("unit".into());
        p.target = Some(SHA.into());
        assert!(plan(&c, &p).is_err());
        assert!(plan(&c, &params("checks.run")).is_err());
    }

    #[test]
    fn deploy_exige_ask_e_sha_completo() {
        let c = config();
        let mut p = params("deploy.staging");
        p.target = Some(SHA.to_uppercase());
        assert!(matches!(
            plan(&c, &p),
            Ok(Plan::Deploy { environment: "staging", ref sha, .. }) if sha == SHA
        ));
        p.target = Some("abc123".into());
        assert!(plan(&c, &p).is_err());
        p.target = Some(SHA.into());
        p.check = Some("unit".into());
        assert!(plan(&c, &p).is_err());
        let mut p = params("deploy.production");
        p.target = Some(SHA.into());
        assert!(plan(&c, &p).is_err());
    }

    #[test]
    fn deploy_nao_vem_de_allow() {
        let mut c = config();
        c.ask.clear();
        c.allow.push("deploy.staging".into());
        let mut p = params("deploy.staging");
        p.target = Some(SHA.into());
        assert!(plan(&c, &p).is_err());
    }

    #[test]
    fn argv_relativo_e_recusado() {
        let mut c = config();
        c.commands.insert("unit".into(), vec!["true".into()]);
        let mut p = params("checks.run");
        p.check = Some("unit".into());
        assert!(plan(&c, &p).is_err());
    }

    #[test]
    fn wrapper_precede_argv_sem_shell() {
        let (program, args) = wrapped_argv(
            Path::new("/usr/bin/sandbox-exec"),
            &["-f".into(), "perfil".into()],
            &["/usr/bin/true".into(), "a b".into()],
        );
        assert_eq!(program, PathBuf::from("/usr/bin/sandbox-exec"));
        assert_eq!(args, ["-f", "perfil", "/usr/bin/true", "a b"]);
        assert!(!args.iter().any(|a| a == "sh" || a == "-c"));
    }

    #[test]
    fn acao_desconhecida_e_recusada() {
        assert!(plan(&config(), &params("git.commit")).is_err());
    }
}

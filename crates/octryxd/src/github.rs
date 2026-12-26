//! A autorização humana vincula uma única sessão viva ao origin. Credenciais e
//! processos de rede ficam no daemon, fora do ambiente do cliente.
#[path = "flow_git.rs"]
mod flow_git;
pub(crate) use flow_git::Patch;
mod gates;
pub(crate) use gates::verified_submission;
mod reads;
mod transport;
mod writes;

use crate::{SessionError, SessionService, sessions::SessionEntry};
use octryx_core::api::{AgentGithubParams as Request, GithubEnableParams, tools};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};
use transport::{api, origin};

type Result<T> = std::result::Result<T, SessionError>;
fn invalid(message: &str) -> SessionError {
    SessionError::InvalidParams(message.into())
}
fn denied() -> SessionError {
    SessionError::Forbidden("GitHub exige autorização humana para esta sessão e este origin".into())
}
fn unavailable() -> SessionError {
    SessionError::Guardrail(
        "Operação GitHub indisponível. Confira gh, autenticação, rede e permissões do daemon."
            .into(),
    )
}

pub(crate) struct Grant {
    repo: String,
    cancel: watch::Sender<bool>,
    watching: Mutex<Option<u64>>,
    pending: Arc<Semaphore>,
    reads: Semaphore,
}

fn valid_repo(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else {
        return false;
    };
    (1..=39).contains(&owner.len())
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && (1..=100).contains(&name.len())
        && !matches!(name, "." | "..")
        && !name.ends_with(".git")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

impl Grant {
    fn active(&self, entry: &SessionEntry) -> bool {
        !*self.cancel.borrow() && !entry.is_exited()
    }
}

impl SessionService {
    pub(crate) async fn github_enable(&self, p: GithubEnableParams) -> Result<Value> {
        let entry = self
            .inner
            .entries
            .read()
            .expect("entries")
            .get(&p.session_id)
            .cloned()
            .ok_or_else(denied)?;
        entry.ensure_tool(tools::GITHUB)?;
        let new = if p.repo == "off" {
            None
        } else {
            if !valid_repo(&p.repo) {
                return Err(invalid("use dono/repositório ou off"));
            }
            origin(&entry.spec.workdir, &p.repo).await?;
            Some(Arc::new(Grant {
                repo: p.repo.clone(),
                cancel: watch::channel(false).0,
                watching: Mutex::new(None),
                pending: Arc::new(Semaphore::new(1)),
                reads: Semaphore::new(2),
            }))
        };
        let mut slot = entry.github.lock().expect("github");
        if entry.is_exited() {
            return Err(denied());
        }
        if let Some(old) = std::mem::replace(&mut *slot, new) {
            old.cancel.send_replace(true);
        }
        Ok(
            json!({"session_id":p.session_id,"repo":p.repo,"enabled":slot.is_some(),"writes":"human_approval"}),
        )
    }

    pub(crate) async fn agent_github(&self, p: Request) -> Result<Value> {
        let entry = self.authenticate(&p.token)?;
        entry.ensure_tool(tools::GITHUB)?;
        if let Some(config) = entry.function_config()
            && !config.permits(&format!("github.{}", p.action))
        {
            return Err(SessionError::Forbidden(
                "ação GitHub fora do escopo da função".into(),
            ));
        }
        let grant = entry
            .github
            .lock()
            .expect("github")
            .clone()
            .ok_or_else(denied)?;
        let mut cancel = grant.cancel.subscribe();
        if !grant.active(&entry) {
            return Err(denied());
        }
        origin(&entry.spec.workdir, &grant.repo).await?;
        let action = p.action.as_str();
        if matches!(action, "prs" | "issues" | "ci" | "logs" | "watch") {
            if p.number == Some(0)
                || p.title.is_some()
                || p.body.is_some()
                || p.tag.is_some()
                || p.target.is_some()
            {
                return Err(invalid("parâmetros de leitura inválidos"));
            }
            if action == "watch" {
                let id = p
                    .number
                    .ok_or_else(|| invalid("informe number da execução"))?;
                {
                    let mut current = grant.watching.lock().expect("watch");
                    if let Some(old) = *current {
                        return Ok(json!({"watching":old,"duplicate":old==id}));
                    }
                    *current = Some(id);
                }
                let service = self.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _=cancel.changed()=>{},
                        _=service.follow_ci(&entry,&grant,id)=>{}
                    }
                    *grant.watching.lock().expect("watch") = None;
                });
                return Ok(json!({"watching":id}));
            }
            let _permit = grant
                .reads
                .try_acquire()
                .map_err(|_| invalid("limite de consultas simultâneas"))?;
            let value = reads::read(&grant.repo, action, p.number).await?;
            return if grant.active(&entry) {
                Ok(value)
            } else {
                Err(denied())
            };
        }
        let permit = grant
            .pending
            .clone()
            .try_acquire_owned()
            .map_err(|_| invalid("já há uma escrita pendente"))?;
        let op = writes::prepare(&p, &entry.spec.workdir, &grant.repo).await?;
        let workspace = self.verify_operation(&entry, &op).await?;
        let command = op.preview(&grant.repo)?;
        if !grant.active(&entry) {
            return Err(denied());
        }
        let (id, rx) = self
            .request_github(&entry, &grant.repo, action, command)
            .await?
            .ok_or_else(denied)?;
        let approval_id = id.clone();
        let service = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let choice = tokio::select! {
                _=cancel.changed()=>None,
                answer=tokio::time::timeout(Duration::from_secs(600),rx)=>answer.ok().and_then(|a|a.ok()),
            };
            let Some(choice) = choice else {
                service.cancel_github(&id).await;
                if grant.active(&entry) {
                    service
                        .publish_runtime_message(
                            &entry.id,
                            None,
                            format!("GitHub {id} expirou sem execução."),
                        )
                        .await;
                }
                return;
            };
            if !grant.active(&entry) || choice.decided_by != "human" {
                return;
            }
            if !choice.approved {
                service
                    .publish_runtime_message(
                        &entry.id,
                        None,
                        format!("GitHub {id} · operação negada."),
                    )
                    .await;
                return;
            }
            if !service
                .verify_operation(&entry, &op)
                .await
                .is_ok_and(|live| live == workspace)
            {
                service.publish_runtime_message(&entry.id,None,format!("GitHub {id} · operação cancelada. Confira o SHA, os checks e a revisão.")).await;
                return;
            }
            let outcome = op
                .execute(&entry.spec.workdir, &grant.repo, || {
                    if !grant.active(&entry) || entry.live_workspace()? != workspace {
                        return Err(denied());
                    }
                    if let Some(ws) = &workspace {
                        gates::coordinate(ws, &op)?;
                    }
                    Ok(())
                })
                .await;
            if grant.active(&entry) {
                let result = outcome.unwrap_or_else(|_| {
                    "resultado não confirmado. Confira o GitHub antes de tentar novamente".into()
                });
                service
                    .publish_runtime_message(&entry.id, None, format!("GitHub {id} · {result}"))
                    .await;
            }
        });
        Ok(json!({"approval_id":approval_id,"status":"pending"}))
    }

    async fn follow_ci(&self, entry: &SessionEntry, grant: &Grant, id: u64) {
        let mut failures = 0;
        for _ in 0..120 {
            if !grant.active(entry) {
                return;
            }
            let state = reads::read(&grant.repo, "ci", Some(id)).await;
            if !grant.active(entry) {
                return;
            }
            match state {
                Ok(value) if value["status"] == "completed" => {
                    let result = value["conclusion"]
                        .as_str()
                        .filter(|s| {
                            s.len() < 32 && s.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
                        })
                        .unwrap_or("unknown");
                    self.publish_runtime_message(
                        &entry.id,
                        None,
                        format!("GitHub {} · CI {id} · {result}", grant.repo),
                    )
                    .await;
                    return;
                }
                Ok(_) => failures = 0,
                Err(_) => {
                    failures += 1;
                    if failures == 3 {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        if grant.active(entry) {
            self.publish_runtime_message(
                &entry.id,
                None,
                format!("GitHub CI {id} · acompanhamento encerrado sem resultado."),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests;

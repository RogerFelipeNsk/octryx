//! Reservas derivadas do log. Pausar ou reiniciar não expira uma reserva.
use crate::{CoreService, SessionError, SessionService};
use octryx_core::project::{BindingStatus, ResolvedProject, authorize_project, resolve_project};
use octryx_core::{
    DeliveryId, Event, Participant, RunId, Task, TaskState, TaskStatus, api::RunStatus,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Identidade efetiva de projeto de uma execução (pasta de origem e ID vinculado opcional).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectIdentity {
    pub workdir: PathBuf,
    pub linked_id: Option<String>,
}

/// Regra única de identidade de projeto entre execuções:
/// mesmo projeto quando a pasta (`workdir`) é igual, OU ambas possuem
/// vínculo `BindingStatus::Linked` no mesmo `project_id`.
pub(crate) fn same_project(a: &ProjectIdentity, b: &ProjectIdentity) -> bool {
    a.workdir == b.workdir || matches!((&a.linked_id, &b.linked_id), (Some(x), Some(y)) if x == y)
}

fn linked_id_from_resolved(resolved: Option<ResolvedProject>) -> Option<String> {
    resolved.and_then(|project| match project.status {
        BindingStatus::Linked if !project.managed_worktree => Some(project.id),
        BindingStatus::Linked
        | BindingStatus::Unbound
        | BindingStatus::PendingConfirmation { .. }
        | BindingStatus::ManagedWorktree => None,
    })
}

fn resolve_linked_id_sync(workdir: &Path, data_dir: &Path, authorize: bool) -> Option<String> {
    let result = if authorize {
        authorize_project(workdir, data_dir)
    } else {
        resolve_project(workdir, data_dir)
    };
    match result {
        Ok(resolved) => linked_id_from_resolved(resolved),
        Err(err) => {
            tracing::warn!(
                workdir = %workdir.display(),
                data_dir = %data_dir.display(),
                authorize,
                error = %err,
                "falha ao resolver identidade do projeto; usando fallback por pasta"
            );
            None
        }
    }
}

/// Resolve a identidade de projeto de uma pasta via `spawn_blocking` para não
/// bloquear o executor Tokio durante espera da trava `projects.lock`.
/// Em erro, timeout, ausência de `data_dir`/manifesto ou `ManagedWorktree`,
/// cai para comparação exclusiva por pasta (`linked_id: None`).
pub(crate) async fn resolve_project_identity(
    workdir: PathBuf,
    data_dir: Option<PathBuf>,
    authorize: bool,
) -> ProjectIdentity {
    let Some(data_dir) = data_dir else {
        return ProjectIdentity {
            workdir,
            linked_id: None,
        };
    };
    let workdir_for_task = workdir.clone();
    let linked_id = match tokio::task::spawn_blocking(move || {
        resolve_linked_id_sync(&workdir_for_task, &data_dir, authorize)
    })
    .await
    {
        Ok(id) => id,
        Err(err) => {
            tracing::warn!(
                workdir = %workdir.display(),
                authorize,
                error = %err,
                "tarefa de resolução de projeto falhou; usando fallback por pasta"
            );
            None
        }
    };
    ProjectIdentity { workdir, linked_id }
}

fn prefix(pattern: &str) -> String {
    let mut parts = Vec::new();
    for component in pattern.split('/') {
        if component == ".." {
            return String::new();
        }
        if component.contains(['*', '?', '[', '{', '\\']) {
            break;
        }
        if !matches!(component, "" | ".") {
            parts.push(component.to_lowercase())
        }
    }
    parts.join("/")
}
fn conflict(a: &Task, b: &Task) -> Option<String> {
    if let (Some(x), Some(y)) = (&a.delivery, &b.delivery)
        && let Some(key) = x.resources.iter().find(|k| y.resources.contains(k))
    {
        return Some(key.clone());
    }
    if a.repo != b.repo {
        return None;
    }
    for x in &a.allowed_paths {
        let p = prefix(x);
        for y in &b.allowed_paths {
            let q = prefix(y);
            if p.is_empty()
                || q.is_empty()
                || p == q
                || p.starts_with(&format!("{q}/"))
                || q.starts_with(&format!("{p}/"))
            {
                return Some(format!("{x} × {y}"));
            }
        }
    }
    None
}

#[derive(Default)]
struct Evidence {
    commit: Option<String>,
    checks: usize,
    reviewer: Option<String>,
    issues: Vec<u64>,
}
impl Evidence {
    fn observe(&mut self, kind: &str, p: &Value, round: u32) {
        if matches!(
            kind,
            "submitted" | "checks.failed" | "assigned" | "changes_requested" | "checks.passed"
        ) {
            *self = Self::default();
        }
        if p["round"].as_u64() != Some(u64::from(round)) {
            return;
        }
        match kind {
            "checks.passed"
                if p["results"]
                    .as_array()
                    .is_some_and(|r| !r.is_empty() && r.iter().all(|x| x["ok"] == true))
                    && ["scope_violations", "sensitive_findings"]
                        .iter()
                        .all(|k| p[k].as_array().is_some_and(Vec::is_empty)) =>
            {
                self.commit = p["commit"]
                    .as_str()
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned);
                self.checks = p["results"].as_array().map_or(0, Vec::len);
            }
            "approved" if self.commit.is_some() && p["verdict"]["verdict"] == "approved" => {
                self.reviewer = p["reviewer_profile"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            "changes_requested" => {
                self.issues = p["verdict"]["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["acceptance_ref"].as_u64())
                    .collect()
            }
            _ => (),
        }
    }
    fn from_events(events: &[Event], state: &TaskState) -> Self {
        let mut proof = Self::default();
        for e in events.iter().filter(|e| e.source == Participant::Core) {
            proof.observe(&e.event_type, &e.payload, state.round);
        }
        proof
    }
    fn ready(&self, status: TaskStatus) -> bool {
        status == TaskStatus::Approved && self.commit.is_some() && self.reviewer.is_some()
    }
}

fn occupied(s: &TaskState) -> bool {
    !s.status.is_terminal() && s.status != TaskStatus::Created
}

// A entrega é uma projeção dos contratos imutáveis e eventos de todas as
// execuções do projeto. Trocar o lead ou reabrir o daemon não duplica tarefas.
struct ProjectTasks {
    tasks: Vec<TaskState>,
    runs: std::collections::HashMap<RunId, RunStatus>,
}

impl SessionService {
    // O chamador que efetua a atribuição mantém task_spawn_lock até o CAS.
    async fn peers(&self, core: &CoreService, id: &RunId) -> Result<ProjectTasks, SessionError> {
        self.ensure_runs_loaded().await?;
        let (requester_workdir, candidates) = {
            let runs = self.inner.runs.read().expect("runs");
            let Some(run) = runs.get(id) else {
                return Err(SessionError::RunNotFound(id.clone()));
            };
            let candidates: Vec<(RunId, PathBuf, RunStatus)> = runs
                .values()
                .map(|r| (r.run_id.clone(), r.workdir.clone(), r.status))
                .collect();
            (run.workdir.clone(), candidates)
        };
        let requester_id =
            resolve_project_identity(requester_workdir, Some(self.inner.data_dir.clone()), true)
                .await;
        let other_ids = if requester_id.linked_id.is_some() {
            let mut distinct: Vec<PathBuf> = candidates
                .iter()
                .filter(|(_, workdir, _)| workdir != &requester_id.workdir)
                .map(|(_, workdir, _)| workdir.clone())
                .collect();
            distinct.sort();
            distinct.dedup();
            if distinct.is_empty() {
                HashMap::new()
            } else {
                let data_dir = self.inner.data_dir.clone();
                match tokio::task::spawn_blocking(move || {
                    distinct
                        .into_iter()
                        .map(|workdir| {
                            let linked_id = resolve_linked_id_sync(&workdir, &data_dir, false);
                            let identity = ProjectIdentity {
                                workdir: workdir.clone(),
                                linked_id,
                            };
                            (workdir, identity)
                        })
                        .collect::<HashMap<_, _>>()
                })
                .await
                {
                    Ok(map) => map,
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            "tarefa de resolução de projetos relacionados falhou; usando fallback por pasta"
                        );
                        HashMap::new()
                    }
                }
            }
        } else {
            HashMap::new()
        };
        let related = candidates
            .into_iter()
            .filter(|(_, workdir, _)| {
                let other = other_ids
                    .get(workdir)
                    .cloned()
                    .unwrap_or_else(|| ProjectIdentity {
                        workdir: workdir.clone(),
                        linked_id: None,
                    });
                same_project(&requester_id, &other)
            })
            .map(|(run_id, _, status)| (run_id, status))
            .collect::<HashMap<_, _>>();
        let mut peers = vec![];
        for tid in core.list_all_task_ids().await? {
            let s = core.get_task(&tid).await?;
            let Some(owner) = s.run_id.as_ref() else {
                continue;
            };
            if let Some(status) = related.get(owner)
                && (owner == id
                    || *status != RunStatus::Ended
                    || s.contract.as_ref().and_then(Task::delivery_id).is_some())
            {
                peers.push(s);
            }
        }
        Ok(ProjectTasks {
            tasks: peers,
            runs: related,
        })
    }
    async fn waiting(
        core: &CoreService,
        task: &Task,
        peers: &[TaskState],
    ) -> Result<Option<String>, SessionError> {
        if let Some(plan) = &task.delivery {
            for id in &plan.depends_on {
                let Some(dep) = peers.iter().find(|s| {
                    s.task_id == *id
                        && s.contract
                            .as_ref()
                            .is_some_and(|dep| task.shares_delivery(dep))
                }) else {
                    return Ok(Some(format!("Dependência indisponível · {id}")));
                };
                if dep.status != TaskStatus::Approved
                    || !Evidence::from_events(&core.list_task_events(id).await?, dep)
                        .ready(dep.status)
                {
                    return Ok(Some(format!("Aguarda revisão e provas de {id}")));
                }
            }
        }
        for peer in peers.iter().filter(|s| s.task_id != task.id && occupied(s)) {
            if let Some(other) = &peer.contract
                && (task.delivery.is_some() || other.delivery.is_some())
                && let Some(key) = conflict(task, other)
            {
                return Ok(Some(format!("Reserva de {} · {key}", peer.task_id)));
            }
        }
        Ok(None)
    }
    // Check the actual checkout, including a reused worktree. A branch may have
    // moved since the simulation, so approval alone cannot authorize a spawn.
    pub(crate) async fn verify_delivery_checkout(
        &self,
        dependencies: &[octryx_core::TaskId],
        checkout: &std::path::Path,
    ) -> Result<(), SessionError> {
        if let Some(gap) = octryx_core::readiness::implementation(checkout)
            .into_iter()
            .find(|c| c.estado == "bloqueado")
        {
            return Err(SessionError::Forbidden(format!(
                "Worktree sem {}. {} Confira se a referência está no commit base.",
                gap.item, gap.proximo
            )));
        }
        let core = CoreService::new(self.inner.bus.clone());
        for id in dependencies {
            let dep = core.get_task(id).await?;
            let proof = Evidence::from_events(&core.list_task_events(id).await?, &dep);
            if !proof.ready(dep.status)
                || !crate::sessions::git_is_ancestor(
                    checkout,
                    proof.commit.as_deref().unwrap_or_default(),
                    "HEAD",
                )?
            {
                return Err(SessionError::Forbidden(format!(
                    "Integre o commit aprovado de {id} na base antes de iniciar"
                )));
            }
        }
        Ok(())
    }
    pub(crate) async fn delivery_wait(&self, task: &Task) -> Result<Option<String>, SessionError> {
        let Some(id) = &task.run_id else {
            return Ok(None);
        };
        let core = CoreService::new(self.inner.bus.clone());
        let peers = match self.peers(&core, id).await {
            // Contratos manuais podem usar uma referência externa, sem run no daemon.
            Err(SessionError::RunNotFound(_)) if task.delivery.is_none() => return Ok(None),
            result => result?,
        };
        Self::waiting(&core, task, &peers.tasks).await
    }
    pub(crate) async fn delivery_report(
        &self,
        core: &CoreService,
        id: &RunId,
        delivery_id: Option<&DeliveryId>,
    ) -> Result<Value, SessionError> {
        let run = self.run_get(id).await?;
        let peers = self.peers(core, id).await?;
        let mut nodes = vec![];
        let mut wave: Vec<&Task> = vec![];
        for s in &peers.tasks {
            let Some(task) = &s.contract else { continue };
            let Some(owner) = s.run_id.as_ref() else {
                continue;
            };
            match delivery_id {
                Some(key) if task.delivery_id() != Some(key) => continue,
                None if owner != id => continue,
                _ => {}
            }
            let status = peers.runs[owner];
            let mut wait = None;
            if s.status == TaskStatus::Created && status == RunStatus::Ended {
                wait = Some("Execução encerrada".to_owned());
            } else if s.status == TaskStatus::Created {
                wait = Self::waiting(core, task, &peers.tasks).await?;
                if wait.is_none() {
                    wait = wave.iter().find_map(|t| {
                        conflict(t, task).map(|key| format!("Simulação · {} · {key}", t.id))
                    });
                }
                if wait.is_none() {
                    wave.push(task)
                }
            }
            let events = core.list_task_events(&s.task_id).await?;
            let proof = Evidence::from_events(&events, s);
            let history: Vec<_> = events
                .iter()
                .rev()
                .filter(|e| e.source == Participant::Core)
                .take(12)
                .map(|e| json!({"kind":e.event_type,"at":e.ts,"round":e.round}))
                .collect();
            let plan = task.delivery.clone().unwrap_or_default();
            let worker = if let Some(Participant::Agent(owner)) = &s.assignee
                && let Ok(sid) = octryx_core::SessionId::new(owner.clone())
            {
                self.inner.bus.get_session(&sid).await?.filter(|info|info.task_id.as_ref()==Some(&task.id))
                    .map(|info|json!({"id":info.session_id,"worktree":info.workdir,"profile":info.profile}))
            } else {
                None
            };
            nodes.push(json!({"id":s.task_id,"delivery_id":plan.id,"run_id":owner,"run_status":status,"status":s.status,"round":s.round,"revision":s.revision,
                "worker":worker,"goal":task.goal,"paths":task.allowed_paths,"limits":task.limits,"rounds_total":s.rounds_total,
                "base":s.base_commit,"criteria":task.acceptance,"depends_on":plan.depends_on,"resources":plan.resources,
                "planned":task.delivery.is_some(),"reserved":occupied(s) && (plan.id.is_some() || status!=RunStatus::Ended),"wait":wait,
                "commit":proof.commit,"reviewer":proof.reviewer,"checks":proof.checks,"issues":proof.issues,
                "ready":proof.ready(s.status),"history":history}));
        }
        let usage = self.delivery_usage(id).await?;
        Ok(
            json!({"run":id,"delivery_id":delivery_id,"status":run.status,"nodes":nodes,"usage":usage}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_results_cannot_attest_a_revision() {
        let mut evidence = Evidence::default();
        evidence.observe(
            "checks.passed",
            &json!({
                "round":1,"results":[],"scope_violations":[],"sensitive_findings":[],"commit":"abc"
            }),
            1,
        );
        evidence.observe(
            "approved",
            &json!({
                "round":1,"reviewer_profile":"review","verdict":{"verdict":"approved"}
            }),
            1,
        );
        assert!(!evidence.ready(TaskStatus::Approved));
    }

    #[test]
    fn correction_invalidates_review_and_requires_new_evidence() {
        let mut e = Evidence::default();
        let verdict =
            json!({"round":1,"reviewer_profile":"review","verdict":{"verdict":"approved"}});
        let checks = json!({"round":1,"results":[{"ok":true}],"scope_violations":[],"sensitive_findings":[],"commit":"abc"});
        e.observe("checks.passed", &checks, 1);
        e.observe(
            "changes_requested",
            &json!({"round":1,"verdict":{"items":[{"acceptance_ref":1}]}}),
            1,
        );
        assert_eq!(e.issues, [1]);
        assert!(e.commit.is_none());
        e.observe("submitted", &Value::Null, 2);
        e.observe("checks.passed", &checks, 2);
        e.observe("approved", &verdict, 2);
        assert!(!e.ready(TaskStatus::Approved));
        let mut corrected = checks;
        corrected["round"] = 2.into();
        corrected["commit"] = "def".into();
        e.observe("checks.passed", &corrected, 2);
        let mut approved = verdict;
        approved["round"] = 2.into();
        e.observe("approved", &approved, 2);
        assert!(e.ready(TaskStatus::Approved));
        assert_eq!(e.commit.as_deref(), Some("def"));
        e.observe("submitted", &Value::Null, 3);
        assert!(!e.ready(TaskStatus::Approved));
    }
}

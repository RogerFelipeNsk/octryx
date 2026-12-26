//! Gates vinculados à entrega da mesma execução. Um novo SHA requer outra avaliação.
use super::{
    Result, SessionEntry, SessionService, api, denied, invalid, origin,
    writes::{self, Operation},
};
use octryx_core::{Event, Participant, RunId, TaskId, TaskStatus};
use serde_json::Value;

pub(crate) fn verified_submission(
    events: &[Event],
    run: &RunId,
    task: &TaskId,
    sha: &str,
    review: bool,
) -> bool {
    let scoped = || {
        events.iter().rev().filter(|e| {
            e.run_id.as_ref() == Some(run)
                && e.task_id.as_ref() == Some(task)
                && e.source == Participant::Core
        })
    };
    let Some(submitted) = scoped().find(|e| e.event_type == "submitted") else {
        return false;
    };
    if submitted.payload["commit"] != sha {
        return false;
    }
    let linked = || scoped().filter(|e| e.causation_id == Some(submitted.id));
    linked()
        .find(|e| matches!(e.event_type.as_str(), "checks.passed" | "checks.failed"))
        .is_some_and(|e| e.event_type == "checks.passed" && e.payload["commit"] == sha)
        && (!review
            || linked()
                .find(|e| matches!(e.event_type.as_str(), "approved" | "changes_requested"))
                .is_some_and(|e| e.event_type == "approved"))
}

fn green(data: &Value, sha: &str) -> bool {
    data["check_runs"].as_array().is_some_and(|runs| {
        !runs.is_empty()
            && data["total_count"].as_u64() == Some(runs.len() as u64)
            && runs.iter().all(|run| {
                run["head_sha"] == sha
                    && run["status"] == "completed"
                    && run["conclusion"] == "success"
            })
    })
}

impl SessionService {
    pub(super) async fn verify_operation(
        &self,
        entry: &SessionEntry,
        op: &Operation,
    ) -> Result<Option<octryx_core::workspace::Workspace>> {
        let workspace = entry.live_workspace()?;
        if let Some(ws) = &workspace {
            coordinate(ws, op)?;
        }
        let Some(config) = entry.function_config() else {
            return Ok(workspace);
        };
        let sha = match op {
            Operation::Push { branch, sha } | Operation::CreatePr { branch, sha, .. } => {
                if !config.allows_branch(branch)
                    || writes::local(&entry.spec.workdir).await? != (branch.clone(), sha.clone())
                {
                    return Err(denied());
                }
                sha
            }
            Operation::Merge { base, sha, .. } => {
                if !config.branches.is_empty() && !config.allows_branch(base) {
                    return Err(denied());
                }
                sha
            }
            Operation::Tag { sha, .. } | Operation::Release { sha, .. } => sha,
        };
        self.verify_flow_target(entry, sha).await?;
        Ok(workspace)
    }

    pub(crate) async fn verify_flow_target(&self, entry: &SessionEntry, sha: &str) -> Result<()> {
        let config = entry.function_config().ok_or_else(denied)?;
        let sha = writes::hash(sha)?;
        let needs = |name: &str| config.require.iter().any(|require| require == name);
        let review = needs("review.approved");
        if review || needs("checks.passed") || needs("same_sha") {
            let core =
                crate::CoreService::with_clock(self.inner.bus.clone(), self.inner.clock.clone());
            let run = entry.run_id.as_ref().ok_or_else(denied)?;
            let mut valid = false;
            for task in core.list_all_task_ids().await? {
                let Some(state) = self.inner.bus.get_task_state(&task).await? else {
                    continue;
                };
                if state.run_id.as_ref() != Some(run)
                    || !(state.status == TaskStatus::Approved
                        || (!review && state.status == TaskStatus::Reviewing))
                {
                    continue;
                }
                if verified_submission(
                    &core.list_task_events(&task).await?,
                    run,
                    &task,
                    &sha,
                    review,
                ) {
                    valid = true;
                    break;
                }
            }
            if !valid {
                return Err(invalid(
                    "entrega sem checks ou revisão exigidos para este SHA na execução",
                ));
            }
        }
        if needs("ci.success") {
            if !config.permits("github.ci") {
                return Err(denied());
            }
            let grant = entry
                .github
                .lock()
                .expect("github")
                .clone()
                .ok_or_else(denied)?;
            if !grant.active(entry) {
                return Err(denied());
            }
            origin(&entry.spec.workdir, &grant.repo).await?;
            let url = format!("/commits/{sha}/check-runs?per_page=100");
            let data = api(&grant.repo, "GET", &url, None).await?;
            if !grant.active(entry) || !green(&data, &sha) {
                return Err(invalid("CI incompleto ou sem sucesso para este SHA"));
            }
        }
        Ok(())
    }
}

/// A coordenação usa apenas referências locais. Cada origin continua exigindo
/// autorização própria e nenhuma credencial de um projeto consulta outro.
pub(super) fn coordinate(ws: &octryx_core::workspace::Workspace, op: &Operation) -> Result<()> {
    let p = ws.current().map_err(|_| denied())?;
    let matches_head = |sha: &String| p.head.as_ref() == Some(sha);
    let blocked = || {
        invalid(
            "entrega coordenada incompleta ou divergente. Confira octryx workspace status, atualize as referências locais e solicite nova aprovação",
        )
    };
    match op {
        Operation::Push { .. } => {}
        Operation::CreatePr { sha, base, .. } => {
            if p.base != *base || p.pr.is_some() || p.head.is_some() && !matches_head(sha) {
                return Err(blocked());
            }
        }
        Operation::Merge { sha, base, number } => {
            if p.base != *base || p.pr != Some(*number) || !matches_head(sha) {
                return Err(blocked());
            }
            let mut required = p.depends_on.clone();
            let mut seen = std::collections::BTreeSet::new();
            while let Some(id) = required.pop() {
                if !seen.insert(id.clone()) {
                    continue;
                }
                let dep = ws.project(&id).map_err(|_| blocked())?;
                if !ws.ready(dep, false) {
                    return Err(blocked());
                }
                required.extend(dep.depends_on.iter().cloned());
            }
        }
        Operation::Tag { tag, sha } | Operation::Release { tag, sha, .. } => {
            if ws.manifest.release.as_ref() != Some(tag)
                || p.target.as_ref() != Some(sha)
                || !ws
                    .manifest
                    .projects
                    .iter()
                    .all(|project| ws.ready(project, matches!(op, Operation::Release { .. })))
            {
                return Err(blocked());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use octryx_core::{EventId, Subject};
    use serde_json::json;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "89abcdef0123456789abcdef0123456789abcdef";

    fn run(id: &str) -> RunId {
        RunId::new(id).unwrap()
    }
    fn task(id: &str) -> TaskId {
        TaskId::new(id).unwrap()
    }

    /// Evento como o Core o emite em `tasks.<id>.<tipo>`.
    fn emit(
        run: &RunId,
        task: &TaskId,
        kind: &str,
        cause: Option<EventId>,
        payload: Value,
    ) -> Event {
        let mut builder = Event::builder(Subject::task(task, kind).unwrap(), kind)
            .run_id(run.clone())
            .task_id(task.clone())
            .round(1)
            .payload(payload);
        if let Some(cause) = cause {
            builder = builder.causation_id(cause);
        }
        builder.build_with_source(Participant::Core, EventId::new(), chrono::Utc::now())
    }

    fn submitted(run: &RunId, task: &TaskId, sha: &str) -> Event {
        emit(
            run,
            task,
            "submitted",
            Some(EventId::new()),
            json!({"commit": sha, "summary": "entrega de teste"}),
        )
    }

    fn checks(run: &RunId, task: &TaskId, sub: &Event, kind: &str, sha: &str) -> Event {
        emit(
            run,
            task,
            kind,
            Some(sub.id),
            json!({"commit": sha, "diff_hash": "abc", "results": [], "scope_violations": []}),
        )
    }

    fn verdict(run: &RunId, task: &TaskId, sub: &Event, kind: &str) -> Event {
        emit(
            run,
            task,
            kind,
            Some(sub.id),
            json!({"round": 1, "verdict": {"verdict": kind, "summary": "ok", "items": []},
                   "reviewer_profile": "claude", "attempts": 1}),
        )
    }

    #[test]
    fn accepts_same_run_task_checks_and_approval() {
        let (r, t) = (run("run-1"), task("task-1"));
        let sub = submitted(&r, &t, SHA);
        let passed = checks(&r, &t, &sub, "checks.passed", SHA);
        let approved = verdict(&r, &t, &sub, "approved");
        let events = [sub, passed, approved];
        assert!(verified_submission(&events, &r, &t, SHA, true));
        assert!(verified_submission(&events, &r, &t, SHA, false));
    }

    #[test]
    fn checks_alone_satisfy_only_without_review() {
        let (r, t) = (run("run-1"), task("task-1"));
        let sub = submitted(&r, &t, SHA);
        let passed = checks(&r, &t, &sub, "checks.passed", SHA);
        let events = [sub, passed];
        assert!(verified_submission(&events, &r, &t, SHA, false));
        assert!(!verified_submission(&events, &r, &t, SHA, true));
    }

    #[test]
    fn rejects_mismatched_sha() {
        let (r, t) = (run("run-1"), task("task-1"));
        let sub = submitted(&r, &t, SHA);
        let events = [
            sub.clone(),
            checks(&r, &t, &sub, "checks.passed", SHA),
            verdict(&r, &t, &sub, "approved"),
        ];
        assert!(!verified_submission(&events, &r, &t, OTHER, true));
        // checks.passed gravado para outro commit não vale para a entrega.
        let events = [
            sub.clone(),
            checks(&r, &t, &sub, "checks.passed", OTHER),
            verdict(&r, &t, &sub, "approved"),
        ];
        assert!(!verified_submission(&events, &r, &t, SHA, true));
    }

    #[test]
    fn rejects_stale_submission() {
        let (r, t) = (run("run-1"), task("task-1"));
        let old = submitted(&r, &t, SHA);
        let events_old = [
            old.clone(),
            checks(&r, &t, &old, "checks.passed", SHA),
            verdict(&r, &t, &old, "approved"),
        ];
        let newer = submitted(&r, &t, OTHER);
        let mut events = events_old.to_vec();
        events.push(newer);
        assert!(!verified_submission(&events, &r, &t, SHA, true));
        assert!(!verified_submission(&events, &r, &t, OTHER, false));
        // Checks e aprovação ligados a outra entrega não valem para a mais recente.
        let again = submitted(&r, &t, SHA);
        events.push(again);
        assert!(!verified_submission(&events, &r, &t, SHA, false));
    }

    #[test]
    fn rejects_failed_checks_and_changes_requested() {
        let (r, t) = (run("run-1"), task("task-1"));
        let sub = submitted(&r, &t, SHA);
        let failed = [sub.clone(), checks(&r, &t, &sub, "checks.failed", SHA)];
        assert!(!verified_submission(&failed, &r, &t, SHA, false));
        assert!(!verified_submission(&failed, &r, &t, SHA, true));
        let rejected = [
            sub.clone(),
            checks(&r, &t, &sub, "checks.passed", SHA),
            verdict(&r, &t, &sub, "changes_requested"),
        ];
        assert!(!verified_submission(&rejected, &r, &t, SHA, true));
    }

    #[test]
    fn rejects_other_run_task_or_source() {
        let (r, t) = (run("run-1"), task("task-1"));
        let sub = submitted(&r, &t, SHA);
        let events = [
            sub.clone(),
            checks(&r, &t, &sub, "checks.passed", SHA),
            verdict(&r, &t, &sub, "approved"),
        ];
        assert!(!verified_submission(&events, &run("run-2"), &t, SHA, true));
        assert!(!verified_submission(
            &events,
            &r,
            &task("task-2"),
            SHA,
            true
        ));
        // Evento do worker com o mesmo tipo não substitui o do Core.
        let forged = Event::builder(Subject::task(&t, "submitted").unwrap(), "submitted")
            .run_id(r.clone())
            .task_id(t.clone())
            .payload(json!({"commit": SHA}))
            .build_with_source(Participant::Human, EventId::new(), chrono::Utc::now());
        assert!(!verified_submission(&[forged], &r, &t, SHA, false));
        // Aprovação ligada a outra entrega não vale.
        let other = submitted(&r, &t, SHA);
        let unlinked = [
            sub.clone(),
            checks(&r, &t, &sub, "checks.passed", SHA),
            verdict(&r, &t, &other, "approved"),
        ];
        assert!(!verified_submission(&unlinked, &r, &t, SHA, true));
    }

    #[test]
    fn ci_requires_every_check_on_exact_sha() {
        let pass = json!({"head_sha":"a","status":"completed","conclusion":"success"});
        let data = json!({"total_count":1,"check_runs":[pass]});
        assert!(green(&data, "a"));
        assert!(!green(&data, "b"));
        assert!(!green(&json!({"total_count":2,"check_runs":[pass]}), "a"));
        assert!(!green(&json!({"total_count":0,"check_runs":[]}), "a"));
        for state in ["skipped", "pending", "failure", "cancelled"] {
            assert!(!green(
                &json!({"total_count":2,"check_runs":[pass,{"head_sha":"a","status":"completed","conclusion":state}]}),
                "a"
            ));
        }
    }
    #[test]
    fn workspace_requires_dependencies_and_all_tags() {
        use octryx_core::workspace::Workspace;
        let root = tempfile::tempdir().unwrap();
        let git = |id: &str, args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(root.path().join(id))
                .args([
                    "-c",
                    "user.name=test",
                    "-c",
                    "user.email=test@example.com",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        };
        for id in ["api", "web"] {
            std::fs::create_dir(root.path().join(id)).unwrap();
            git(id, &["init", "-b", "main"]);
            git(id, &["commit", "--allow-empty", "-m", id]);
        }
        let mut ws = Workspace::discover(root.path()).unwrap();
        ws.selected = Some("web".into());
        ws.manifest.release = Some("v1".into());
        let sha = git("web", &["rev-parse", "HEAD"]);
        let web = &mut ws.manifest.projects[1];
        web.depends_on.push("api".into());
        web.head = Some(sha.clone());
        web.target = Some(sha.clone());
        web.pr = Some(2);
        let merge = Operation::Merge {
            sha: sha.clone(),
            base: "main".into(),
            number: 2,
        };
        let tag = Operation::Tag {
            tag: "v1".into(),
            sha: sha.clone(),
        };
        let release = Operation::Release {
            tag: "v1".into(),
            sha,
            title: "r".into(),
            body: "b".into(),
        };
        let sub = root.path().join("web/src");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(
            root.path().join(octryx_core::workspace::FILE),
            ws.manifest.encode().unwrap(),
        )
        .unwrap();
        let mut ws = Workspace::configured(&sub).unwrap().unwrap();
        assert_eq!(ws.selected.as_deref(), Some("web"));
        assert!(coordinate(&ws, &merge).is_err());
        assert!(coordinate(&ws, &tag).is_err());
        let api = &mut ws.manifest.projects[0];
        api.head = Some(git("api", &["rev-parse", "HEAD"]));
        api.target = api.head.clone();
        api.pr = Some(1);
        coordinate(&ws, &merge).unwrap();
        coordinate(&ws, &tag).unwrap();
        git("web", &["tag", "v1"]);
        assert!(coordinate(&ws, &release).is_err());
        git("api", &["tag", "v1"]);
        coordinate(&ws, &release).unwrap();
        git("api", &["commit", "--allow-empty", "-m", "changed"]);
        assert!(coordinate(&ws, &release).is_err());
        assert!(coordinate(&ws, &merge).is_err());
    }
}

//! Transferência de alterações entre worktrees da mesma execução.
//! O patch é uma árvore imutável de Git. O cliente nunca fornece caminhos,
//! opções do Git, endereços ou comandos para aplicar no daemon.
use super::{
    Result, SessionEntry, SessionService, invalid,
    transport::{command, git, run},
    writes::{hash, local, safe},
};
use crate::SessionError;
use octryx_core::{
    Participant, SessionId, TaskId, TaskState, TaskStatus,
    api::{AgentFlowParams, TaskSignal, TaskSignalParams, tools},
    config::FunctionConfig,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub(crate) struct Patch {
    task: TaskId,
    branch: String,
    base: String,
    tree: String,
}

fn scope_error() -> SessionError {
    SessionError::Forbidden("operação fora do contrato, da branch ou da execução autorizada".into())
}

fn check_path(name: &str) -> Result<()> {
    if name.len()>512 || name.contains('\\') || !safe(name) || name.chars().any(char::is_control)
        || name.split('/').any(|component|{
        let c=component.to_ascii_lowercase();
        matches!(c.as_str(),""|"."|".."|".git"|".octryx"|".ssh"|".aws"|".codex"|".claude"|".kiro"|".agents"|"octryx.toml"|"credentials.json"|"auth.json"|".netrc"|".npmrc"|".pypirc"|".envrc"|"id_rsa"|"id_dsa"|"id_ecdsa"|"id_ed25519"
            // Arquivos que alteram filtros/submódulos do Git e aliases NTFS de .git.
            |".gitmodules"|".gitattributes"|".gitconfig"|"git~1") || c==".env" || c.starts_with(".env.") || c.ends_with(".pem") || c.ends_with(".key")
    }){return Err(scope_error())}
    Ok(())
}

fn scope(paths: &[String], task: &TaskState, config: &FunctionConfig) -> Result<()> {
    let allowed = &task
        .contract
        .as_ref()
        .ok_or_else(scope_error)?
        .allowed_paths;
    if !octryx_checks::validate_scope(paths, allowed)
        .map_err(|_| scope_error())?
        .is_empty()
    {
        return Err(scope_error());
    }
    // GitFlow é limitado pelo contrato da tarefa de destino. A função que
    // edita arquivos também respeita a lista de escrita local do humano.
    if (config.permits("contract.write") || !config.write.is_empty())
        && paths.iter().any(|p| {
            !config
                .write
                .iter()
                .any(|base| Path::new(p).starts_with(base))
        })
    {
        return Err(scope_error());
    }
    Ok(())
}

struct Snapshot {
    temp: tempfile::TempDir,
    root: PathBuf,
    objects: PathBuf,
}

impl Snapshot {
    async fn new(dir: &Path) -> Result<Self> {
        let root = dir.canonicalize().map_err(|_| scope_error())?;
        let top = git(dir, &["rev-parse", "--show-toplevel"]).await?;
        if Path::new(&top) != root {
            return Err(scope_error());
        }
        let objects = PathBuf::from(
            git(
                dir,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "objects",
                ],
            )
            .await?,
        );
        if !objects.is_absolute() {
            return Err(scope_error());
        }
        let temp = tempfile::tempdir().map_err(|_| scope_error())?;
        run(
            command("git", temp.path(), false).args(["init", "--bare", "--quiet", "--template="]),
            None,
            10,
        )
        .await?;
        octryx_core::git_snapshot::prepare_git_dir(temp.path(), None, None)
            .map_err(|_| scope_error())?;
        Ok(Self {
            root,
            temp,
            objects,
        })
    }
    fn cmd(&self) -> tokio::process::Command {
        let mut c = command("git", &self.root, false);
        c.env("GIT_DIR", self.temp.path())
            .env("GIT_WORK_TREE", &self.root)
            .env("GIT_OBJECT_DIRECTORY", &self.objects)
            .env("GIT_AUTHOR_NAME", "Octryx GitFlow")
            .env("GIT_COMMITTER_NAME", "Octryx GitFlow")
            .env("GIT_AUTHOR_EMAIL", "gitflow@users.noreply.github.com")
            .env("GIT_COMMITTER_EMAIL", "gitflow@users.noreply.github.com")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "commit.gpgsign=false",
            ]);
        c
    }
    async fn call(&self, args: &[&str]) -> Result<String> {
        let bytes = run(self.cmd().args(args), None, 20).await?;
        String::from_utf8(bytes).map_err(|_| scope_error())
    }
    async fn tree(&self, base: &str) -> Result<String> {
        self.call(&["read-tree", base]).await?;
        self.call(&[
            "add",
            "--all",
            "--",
            ".",
            ":(exclude).octryx",
            ":(exclude).octryx/**",
        ])
        .await?;
        hash(self.call(&["write-tree"]).await?.trim())
    }
    async fn paths(&self, base: &str, tree: &str) -> Result<Vec<String>> {
        let diff = self
            .call(&[
                "diff-tree",
                "--no-commit-id",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "-r",
                "--raw",
                "-z",
                base,
                tree,
            ])
            .await?;
        let mut parts = diff.split_terminator('\0');
        let mut paths = Vec::new();
        while let Some(meta) = parts.next() {
            let mut fields = meta.trim_start_matches(':').split_whitespace();
            for mode in [fields.next(), fields.next()] {
                if !matches!(mode, Some("000000" | "100644" | "100755")) {
                    return Err(scope_error());
                }
            }
            let path = parts.next().ok_or_else(scope_error)?;
            check_path(path)?;
            if paths.len() >= 128 {
                return Err(invalid("patch excede 128 arquivos"));
            }
            paths.push(path.to_string());
        }
        Ok(paths)
    }
    async fn diff(&self, base: &str, tree: &str) -> Result<String> {
        let data = self
            .call(&[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-color",
                "--binary",
                base,
                tree,
                "--",
            ])
            .await?;
        if data.len() > 512 * 1024
            || data.contains("GIT binary patch")
            || data.contains("github_pat_")
            || octryx_checks::sanitize_text(&data) != data
        {
            return Err(invalid("patch binário, sensível ou acima de 512 KiB"));
        }
        Ok(data)
    }
    async fn apply(&self, base: &str, tree: &str) -> Result<()> {
        if self.tree(base).await?
            != self
                .call(&["rev-parse", &format!("{base}^{{tree}}")])
                .await?
                .trim()
        {
            return Err(invalid("o destino precisa estar limpo"));
        }
        // Índice descartável e atributos neutros impedem a execução de filtros.
        self.call(&["read-tree", "-m", "-u", base, tree]).await?;
        if self.tree(base).await? != tree {
            return Err(scope_error());
        }
        Ok(())
    }
    async fn commit(&self, branch: &str, base: &str, tree: &str, message: &str) -> Result<String> {
        if message.trim().is_empty()
            || message.len() > 512
            || !safe(message)
            || message.contains('\n')
        {
            return Err(invalid("mensagem de commit inválida"));
        }
        let id = hash(
            self.call(&["commit-tree", tree, "-p", base, "-m", message])
                .await?
                .trim(),
        )?;
        if local(&self.root).await? != (branch.into(), base.into())
            || self.tree(base).await? != tree
        {
            return Err(scope_error());
        }
        let mut cmd = command("git", &self.root, false);
        cmd.args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "update-ref",
            "--no-deref",
            &format!("refs/heads/{branch}"),
            &id,
            base,
        ]);
        run(&mut cmd, None, 10).await?;
        Ok(id)
    }
}

impl SessionService {
    async fn flow_owner(&self, entry: &SessionEntry) -> Result<TaskState> {
        let task = entry
            .info
            .lock()
            .expect("session info")
            .task_id
            .clone()
            .ok_or_else(scope_error)?;
        let state = self
            .inner
            .bus
            .get_task_state(&task)
            .await?
            .ok_or_else(scope_error)?;
        entry.verify_project(&state)?;
        let Some(Participant::Agent(owner)) = &state.assignee else {
            return Err(scope_error());
        };
        let owner = SessionId::new(owner.clone()).map_err(|_| scope_error())?;
        if self.resolve_latest_session_id(&owner) != entry.id
            || state.status != TaskStatus::InProgress
            || entry.run_id.is_none()
            || state.run_id != entry.run_id
            || entry.is_exited()
            || !entry.spec.managed_worktree
        {
            return Err(scope_error());
        }
        Ok(state)
    }

    async fn source_patch(&self, entry: &SessionEntry, task: &TaskId) -> Result<Patch> {
        let source = self
            .inner
            .entries
            .read()
            .expect("entries")
            .values()
            .find(|candidate| {
                candidate.id != entry.id
                    && !candidate.is_exited()
                    && candidate.run_id == entry.run_id
                    && candidate.info.lock().expect("info").task_id.as_ref() == Some(task)
            })
            .cloned()
            .ok_or_else(scope_error)?;
        let state = self.flow_owner(&source).await?;
        let patch = source
            .flow_patch
            .lock()
            .await
            .clone()
            .ok_or_else(scope_error)?;
        if patch.task != state.task_id
            || !source
                .function_config()
                .is_some_and(|cfg| cfg.permits("patch.submit"))
            || local(&source.spec.workdir).await? != (patch.branch.clone(), patch.base.clone())
        {
            return Err(scope_error());
        }
        Ok(patch)
    }

    pub(crate) async fn agent_flow(&self, p: AgentFlowParams) -> Result<Value> {
        let entry = self.authenticate(&p.token)?;
        entry.ensure_tool(tools::FLOW)?;
        let cfg = entry.function_config().ok_or_else(scope_error)?;
        let action = p.action.as_str();
        if !cfg.permits(action) {
            return Err(scope_error());
        }
        if matches!(
            action,
            "checks.run" | "deploy.staging" | "deploy.production"
        ) {
            return self.run_flow_check(&entry, &p).await;
        }
        if p.check.is_some()
            || p.message.is_some() && action != "git.commit"
            || p.task_id.is_some() && action != "patch.apply"
            || p.target.is_some()
                && !matches!(action, "patch.apply" | "git.commit" | "artifact.verify")
        {
            return Err(invalid("parâmetros incompatíveis com ação"));
        }
        let dir = &entry.spec.workdir;
        let target = || hash(p.target.as_deref().unwrap_or_default());
        if action == "artifact.verify" {
            let sha = target()?;
            if git(
                dir,
                &["rev-parse", "--verify", &format!("{sha}^{{commit}}")],
            )
            .await?
                != sha
            {
                return Err(scope_error());
            }
            self.verify_flow_target(&entry, &sha).await?;
            return Ok(json!({"verified_commit":sha,"requirements":cfg.require}));
        }
        let state = self.flow_owner(&entry).await?;
        let (branch, base) = local(dir).await?;
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(scope_error)?;
        if branch != format!("octryx/{name}") {
            return Err(scope_error());
        }
        if matches!(action, "patch.apply" | "git.commit") && !cfg.allows_branch(&branch) {
            return Err(scope_error());
        }
        let snapshot = Snapshot::new(dir).await?;
        if action == "git.log" {
            let history = snapshot
                .call(&["log", "--format=%H", "-10", &base, "--"])
                .await?;
            return Ok(json!({"commits":history.lines().map(hash).collect::<Result<Vec<_>>>()?}));
        }
        let patch = if action == "patch.apply" {
            let patch = self
                .source_patch(&entry, p.task_id.as_ref().ok_or_else(scope_error)?)
                .await?;
            if patch.base != base || target()? != patch.tree {
                return Err(scope_error());
            }
            Some(patch)
        } else {
            None
        };
        let mut slot = entry.flow_patch.lock().await;
        let tree = match &patch {
            Some(source) => source.tree.clone(),
            None => snapshot.tree(&base).await?,
        };
        let paths = snapshot.paths(&base, &tree).await?;
        scope(&paths, &state, cfg)?;
        if action == "git.status" {
            return Ok(json!({"branch":branch,"base":base,"tree":tree,"untrusted_paths":paths}));
        }
        let diff = snapshot.diff(&base, &tree).await?;
        if action == "git.diff" {
            return Ok(
                json!({"tree":tree,"truncated":diff.chars().count()>4096,"untrusted_diff":diff.chars().take(4096).collect::<String>()}),
            );
        }
        if paths.is_empty() {
            return Err(invalid("nenhuma mudança para entregar"));
        }
        if self.flow_owner(&entry).await?.revision != state.revision
            || local(dir).await? != (branch.clone(), base.clone())
        {
            return Err(scope_error());
        }
        match action {
            "patch.submit" | "patch.apply" => {
                if patch.is_some() {
                    snapshot.apply(&base, &tree).await?;
                }
                let report =
                    json!({"task_id":state.task_id,"base":base,"tree":tree,"files":paths.len()});
                *slot = Some(Patch {
                    task: state.task_id,
                    branch,
                    base,
                    tree,
                });
                Ok(report)
            }
            "git.commit" => {
                if target()? != tree
                    || slot
                        .as_ref()
                        .is_some_and(|p| p.tree != tree || p.base != base)
                {
                    return Err(scope_error());
                }
                entry.ensure_tool(tools::SUBMIT)?;
                let sha = snapshot
                    .commit(
                        &branch,
                        &base,
                        &tree,
                        p.message.as_deref().unwrap_or_default(),
                    )
                    .await?;
                *slot = None;
                drop(slot);
                let submitted = self
                    .task_signal(TaskSignalParams {
                        token: p.token,
                        signal: TaskSignal::Submitted {
                            commit: sha.clone(),
                            summary: None,
                        },
                    })
                    .await;
                Ok(json!({"commit":sha,"submitted":submitted.is_ok()}))
            }
            _ => Err(invalid("ação local desconhecida")),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{Snapshot, check_path};
    use std::path::Path;

    fn g(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(dir)
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Teste")
            .env("GIT_AUTHOR_EMAIL", "teste@example.com")
            .env("GIT_COMMITTER_NAME", "Teste")
            .env("GIT_COMMITTER_EMAIL", "teste@example.com")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    #[tokio::test]
    async fn snapshot_roundtrip_with_real_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let main = root.join("main");
        std::fs::create_dir(&main).unwrap();
        g(&main, &["init", "--quiet", "--template=", "-b", "main"]);
        std::fs::write(main.join("a.txt"), "um\n").unwrap();
        g(&main, &["add", "."]);
        g(&main, &["commit", "--quiet", "-m", "base"]);
        let base = g(&main, &["rev-parse", "HEAD"]);
        let src = root.join("src");
        let dst = root.join("dst");
        for (w, b) in [(&src, "octryx/src"), (&dst, "octryx/dst")] {
            g(
                &main,
                &["worktree", "add", "--quiet", "-b", b, w.to_str().unwrap()],
            );
        }

        std::fs::write(src.join("a.txt"), "um\ndois\n").unwrap();
        std::fs::create_dir(src.join("docs")).unwrap();
        std::fs::write(src.join("docs/b.md"), "novo\n").unwrap();
        let s = Snapshot::new(&src).await.unwrap();
        let tree = s.tree(&base).await.unwrap();
        let mut paths = s.paths(&base, &tree).await.unwrap();
        paths.sort();
        assert_eq!(paths, ["a.txt", "docs/b.md"]);
        let diff = s.diff(&base, &tree).await.unwrap();
        assert!(diff.contains("+dois") && diff.contains("+++ b/docs/b.md"));

        let d = Snapshot::new(&dst).await.unwrap();
        d.apply(&base, &tree).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dst.join("a.txt")).unwrap(),
            "um\ndois\n"
        );
        assert_eq!(
            std::fs::read_to_string(dst.join("docs/b.md")).unwrap(),
            "novo\n"
        );
        let sha = d
            .commit("octryx/dst", &base, &tree, "feat: aplica")
            .await
            .unwrap();
        assert_eq!(g(&dst, &["rev-parse", "HEAD"]), sha);
        assert_eq!(g(&dst, &["rev-parse", "HEAD^{tree}"]), tree);
        assert_eq!(g(&dst, &["rev-parse", "HEAD^"]), base);
        assert!(d.apply(&base, &tree).await.is_err());
    }

    #[test]
    fn accepts_ordinary_paths() {
        for p in [
            "src/main.rs",
            "docs/a.md",
            "crates/x/Cargo.toml",
            ".gitignore",
        ] {
            assert!(check_path(p).is_ok(), "{p}");
        }
    }

    #[test]
    fn rejects_traversal_and_malformed_paths() {
        for p in [
            "", "/abs", "a//b", "a/", "../x", "a/../b", "./a", "a\\b", "a\nb",
        ] {
            assert!(check_path(p).is_err(), "{p:?}");
        }
        assert!(check_path(&"a/".repeat(300)).is_err());
    }

    #[test]
    fn rejects_sensitive_and_git_control_paths() {
        for p in [
            ".git/config",
            "a/.GIT/hooks/x",
            ".octryx/task.json",
            ".env",
            "a/.env.local",
            "k/server.pem",
            "k/a.KEY",
            ".ssh/id_rsa",
            ".gitmodules",
            "x/.gitattributes",
            "GIT~1/config",
            ".npmrc",
            "octryx.toml",
            ".kiro/settings.json",
        ] {
            assert!(check_path(p).is_err(), "{p}");
        }
    }
}

# Multiple repositories

Use a separate lead run for each project. From a folder with two Git repositories named `api` and `web`, run

```sh
octryx workspace list --json
octryx workspace init
```

Listing is read-only. Discovery stops at a Git root, including a linked worktree. Otherwise it inspects immediate, non-hidden child directories, skips symlinks and stops with an error above 512 entries. Initialization creates only `octryx.workspace.toml`, never initializes Git and refuses to overwrite a manifest. Without a manifest, the usual single-repository and plain-folder launch behavior stays available.

Edit the generated file before launching a lead. Review the base branches, which default to the checked-out branches or HEAD when detached. Paths are direct child names, or `.` for a single Git root. Use up to 64 projects with distinct, case-insensitive ASCII identifiers. Avoid overlapping manifests. Managed workspaces require a conventional shared Git directory named `.git`. Bare repositories and separate Git directories are outside this layout.

```toml
release = "v1.2.0"

[[projects]]
id = "api"
path = "api"
base = "main"

[[projects]]
id = "web"
path = "web"
base = "main"
depends_on = ["api"]
```

The parent selects no project. Entering a listed child, a subdirectory or an external worktree linked to its main Git directory also selects it. Ambiguous matches are rejected. Run `octryx status` there to see the selection, or `octryx workspace status --json` for the dependency order and remaining steps. The agent status includes the project ID. Task creation defaults to that ID and its base. An explicit task base can select another existing local ref in the same project. For human task creation use the selected project directory with one active run or supply its run ID. Managed worktrees, specialized agents, reviews and submissions follow that run. Changing paths, identifiers, bases or dependencies requires a new run. To resume, restore the original topology and launch the same project with the usual resume flags.

## Project permissions

Before launching a managed project, review and install the global functions and workflow from [the example](workflows.example.toml). Set `workflow = "entrega"` above the first table in each project’s `octryx.toml`. Managed projects require OS confinement. Start each lead from the workspace with `octryx workspace run web codex`. Direct workers require delegation by the lead.

Use the assistant to inspect rule sources, simulate a task and propose restrictions. Only a human outside the sandbox can confirm a change with `--apply`. It backs up the manifest and leaves global policy intact.

```sh
octryx workspace permissions web implementacao --action contract.write --path src/app.rs --task-path 'src/**' --json
octryx workspace permissions web gitflow --deny github.push --apply
octryx workspace permissions web coordenador --delegate-only --apply
```

The delegation preset retains task creation, delegation and status when already granted. Simulation reports policy eligibility. Actual execution also checks the session, existing task roots, resource, approvals and applicable commit SHA.

Place `[access]` before the first project and `[projects.access]` under the relevant project. For example,

```toml
[access]
write = ["src", "tests"]
checks = ["unit"]

[[projects]]
id = "web"
path = "web"
base = "main"

[projects.access]
read = ["src", "tests"]
write = ["src"]
deny = ["github.push"]
domains = ["api.example.org"]
credentials = []

[projects.access.functions]
implementacao = ["contract.write"]
```

Restrictions accumulate across global policy, project configuration, workspace, repository, function and task. A denial wins. The worker sandbox makes writable paths readable, so contract writes must also fall within the effective read roots. Checks refer to registered command names. Network hosts and individual external credential files require explicit project lists matching global strict settings. Both default to empty. Credentials must be regular files outside the workspace without links. Never put tokens in the manifest. Start a new run after changing access rules.

## Resuming a project

Use `octryx runs --all` to identify the paused run, then resume from the selected project directory with `octryx codex --resume RUN_ID` or the corresponding lead profile. Restore the saved project layout first if it changed. GitHub grants belong to the session. Enable access again for the new session and check the remote state before retrying writes.

When a run ends, review [worktree cleanup](../README.md#cleaning-old-worktrees). The worktree may be retained even after the PR was merged if the submitted commit cannot be verified as an ancestor of the main branch.

## Coordinating delivery

1. Prepare each PR against its configured base, which must match the GitHub default branch for PR creation. In each project table record `pr` as a positive PR number and `head` as its full lowercase commit SHA before requesting a merge. Use the order from `workspace status`.
2. After confirming a merge, update the local base branch and record its exact commit in `target`. The PR head must be an ancestor of that commit. Squash merges that discard the original head do not satisfy this check. Dependents wait for all upstream projects.
3. Before requesting a tag, set the shared `release` name and confirm every project's PR, head and target. Before requesting a release, bring each verified tag into its local repository. All tags must resolve to their respective targets. The GitHub integration still requires separate authorizations and approvals per origin.
4. After interruption, check each remote for completed operations, refresh local refs, correct the manifest and run `octryx workspace status` again. Retry only missing steps. A changed delivery plan invalidates a pending operation.

These checks use local refs and the PR information you recorded. They do not query other projects with the selected project's credentials. The GitHub integration checks readiness before each operation. Independent remote writes cannot be atomic across repositories. External shell commands and automatic publishing workflows triggered by tags need their own coordination.

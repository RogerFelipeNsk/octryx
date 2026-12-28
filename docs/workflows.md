# Workflows

A workflow gives each agent in a run a named **function** with an explicit list of permissions. A lead can delegate only to the functions you list, and anything not granted is denied.

Workflows are opt-in. Without an active workflow, Octryx behaves as before.

A complete starting point is in [`workflows.example.toml`](workflows.example.toml).

## Concepts

- **Function** (`[functions.<name>]`): a profile plus a set of permissions.
- **Workflow** (`[workflows.<name>]`): one lead function, a list of other functions (`roles`), and `default = "deny"`.
- **Action**: a permission string such as `git.commit` or `checks.run`. Actions in `allow` remain subject to session grants, scope and configured requirements. Actions in `ask` always need a human decision.

Names (functions, workflows, checks) may contain only letters, digits, `_` and `-`.

## Enable a workflow

1. Review `workflows.example.toml` and merge the sections you want into `~/.config/octryx/config.toml`. Privileged settings must live in this global file. This includes delegation, registered commands, `ask` actions, `github.*`, `git.commit`, `patch.apply` and `checks.run`. A project file cannot add them or widen a global function.
2. Activate the workflow in the project's `octryx.toml`, at the top level before the first table:

   ```toml
   workflow = "entrega"
   ```

Declaring a workflow does not activate it. Only the `workflow` key does. To try the example, run `octryx config show` in the project first. Confirm that the configuration loads and adapt the strict grants to the installed clients. Then start the configured lead with `octryx codex`. In a second terminal, use `octryx sessions` and `octryx sessions show SESSION_ID` to inspect the assigned function and permissions. The example commands use `/bin/echo` and do not test or deploy an application.

## Prerequisites

- Every function's `profile` must be a configured agent profile.
- The OS sandbox must be on for the lead and the workers: `policy.lead_sandbox = "os"` and `policy.worker_sandbox = "os"`.
- If the lead uses the `codex` adapter, set `policy.codex_lead_sandbox = "none"` together with `lead_sandbox = "os"`, so sandboxes are not nested. Other Codex leads that inherit the same global policy are affected too.
- The workflow needs exactly one function of role `reviewer`, and at most one `qa`. The reviewer role must be read-only and one-shot.
- The lead function must have role `lead`. Its `delegate` list must be a subset of the workflow's `roles`, and it must also allow `agent.delegate`.
- Workers in a workflow must run in a managed worktree.
- The `lead` function is not listed in `roles`.

Roles are `lead`, `worker`, `implementation`, `qa`, `reviewer`, `gitflow` and `release`. If you omit `role`, it is inferred from the function name (`implementacao`, `testes`, `revisao`, `publicacao` and the English equivalents). The workflow's lead is always `lead`. Any other name becomes `worker`.

## Sandbox

Workflow checks run in a strict sandbox configured under `[sandbox.strict]`:

```toml
[policy]
lead_sandbox = "os"
worker_sandbox = "os"
checks_network = "deny"

[sandbox.strict]
read = []      # extra read-only paths (client libraries, individual auth files)
write = []     # extra writable paths
domains = []   # API hosts the configured clients need
```

Grant only what the clients need. Do not add the whole project, your home directory or Git metadata. Adapt the lists to your local clients before launching them.

## Configuration reference

| Field | Meaning |
| --- | --- |
| `profile` | Agent profile that runs this function. |
| `role` | One of the roles above. |
| `allow` | Actions allowed without approval. |
| `ask` | Actions that need a human decision each time. |
| `read`, `write` | Project-relative paths. `read` needs `project.read` or `snapshot.read`. `write` needs `contract.write` or `patch.apply`. Paths cannot use `..`, `~`, globs, or sensitive names such as `.git`, `.env`, `.ssh`. |
| `checks` | Names of registered checks. Required when `checks.run` is allowed. |
| `commands` | Absolute-path argv for each check or deploy action. Set only in the global config. |
| `branches` | Exact branch names or prefixes ending in `/*`. Required for `git.commit`, `github.push` and `github.create_pr`. |
| `delegate` | Functions a lead may start. Lead only. |
| `require` | Conditions that must hold before the action: `checks.passed`, `review.approved`, `ci.success`, `same_sha`. `ci.success` needs `github.ci`. |

## Permissions

| Action | Roles | Purpose |
| --- | --- | --- |
| `message` | all except reviewer | Messaging tools (`send`, `ask`, `reply`, `read_inbox`, `ack`, `wait_for_events`). |
| `status` | all except reviewer | `status` tool. |
| `task.create`, `task.update_base`, `review.summary`, `playbook.read`, `run.pause`, `run.end`, `agent.delegate` | lead | `create_task`, `update_task_base`, `read_review`, `get_playbook`, `pause_run`, `end_run`, `spawn_agent`. |
| `task.submit`, `patch.submit` | implementation, worker | Deliver work (`submit`, or a patch for GitFlow). |
| `contract.write` | implementation, worker, gitflow | Edit files inside the task contract. |
| `project.read` | all except reviewer | Read the configured project paths. |
| `snapshot.read`, `review.submit` | reviewer | Read the snapshot and submit the review. |
| `diff.read` | reviewer, gitflow | Read diffs. |
| `checks.report` | all except lead and reviewer | Report check results (`report_progress`). |
| `checks.run` | implementation, worker, qa | Run a registered check by name. |
| `git.status`, `git.log`, `git.diff`, `git.commit`, `patch.apply` | gitflow | Local Git operations through the `flow` tool. |
| `github.prs`, `github.issues`, `github.ci`, `github.watch`, `github.logs` | gitflow, release, lead, qa | Read GitHub data. |
| `artifact.verify` | release, qa | Verify a commit against the `require` rules. |

`ask`-only actions:

| Action | Role |
| --- | --- |
| `github.push`, `github.create_pr` | gitflow |
| `github.merge`, `github.tag`, `github.release`, `deploy.staging`, `deploy.production` | release |

A reviewer gets no messaging, task or flow tools.

## Delegation example

The lead delegates by function name with `spawn_agent`:

```json
{
  "function": "implementacao",
  "task_id": "feature-login",
  "prompt": "Implement the login form described in the task contract."
}
```

Rules:

- Only the workflow's lead can delegate, and only to functions in its `delegate` list.
- `profile` is optional. If given, it must match the function's profile.
- The lead cannot delegate to itself or to another lead function.
- The task is created first with `create_task`, which defines `goal`, `acceptance`, `allowed_paths` and optional `checks`.

For the example workflow, use the following sequence.

1. Have `coordenador` create separate implementation and GitFlow tasks with the same base commit and compatible path contracts. Use the actual task IDs returned by Octryx.
2. Have `implementacao` edit the allowed files and call `flow` with action `patch.submit`. Keep this session alive. This records a tree for handoff and leaves the source task in progress.
3. In the GitFlow task, call `patch.apply` with the source task ID and returned tree hash. Inspect the changes before calling `git.commit` with that tree hash and a commit message. Check the returned `submitted` flag.
4. The submitted commit goes through checks and review. A separate QA task can run registered checks in its own checkout. Its result does not replace the checks on the submitted commit.
5. A human enables GitHub for each authorized session with `octryx github SESSION_ID OWNER/REPO`. Push and PR creation require approval and the configured checks and review on the exact commit.
6. The release function can watch CI and request approval for merge, tag, release or deployment. A merge commit with a new SHA needs its own evidence when the workflow requires the same SHA.

## The `flow` tool

Functions use one `flow` tool, with an `action` and only the fields that action takes:

| Action | Fields |
| --- | --- |
| `git.status`, `git.log`, `git.diff` | none |
| `patch.submit` | none |
| `patch.apply` | `task_id` (source task) and `target` (tree hash) |
| `git.commit` | `message` (single line, up to 512 bytes) and `target` (tree hash) |
| `checks.run` | `check` (a name from the function's `checks`) |
| `artifact.verify` | `target` (full 40-character commit SHA) |
| `deploy.staging`, `deploy.production` | `target` (full 40-character commit SHA) |

The tool is available only if the function permits at least one of these actions. Every call is checked against the function again.

## What the checks establish

- `artifact.verify` resolves a local commit and evaluates the configured requirements for that SHA. It does not download a release, hash a package or verify a build attestation. Use the [release guide](releasing.md) for those steps.
- `ci.success` needs the `github.ci` permission and an active GitHub session grant. Octryx checks the repository origin and requires a nonempty, complete set of successful GitHub check runs on the exact SHA. It requests up to 100 check runs and rejects incomplete results.
- Local delivery evidence comes from the same Octryx run. A successful standalone `checks.run` command does not create that evidence.

## Approvals

- `ask` actions wait for a human. Deploys wait up to 10 minutes. If the request expires, is denied, or the run is paused, nothing runs.
- Deploy actions must be in `ask`. Putting them in `allow` is refused.
- Before a deploy runs, Octryx re-checks the commit against the function's `require` rules.
- A deploy runs the registered command with no inherited environment, outside the checkout, and receives `OCTRYX_TARGET_SHA` and `OCTRYX_ENVIRONMENT`.
- GitHub writes (`push`, `create_pr`, `merge`, `tag`, `release`) also need approval.

## Registered commands

Checks and deploys do not run agent-supplied commands. The agent chooses only a check name or a commit SHA. The command comes from `commands` in the global config:

```toml
[functions.testes.commands]
unit = ["/usr/bin/make", "test"]

[functions.publicacao.commands]
"deploy.staging" = ["/opt/deploy/staging.sh"]
```

- The first element must be an absolute path. Commands are never run through a shell.
- Every name in `checks` needs an entry, and so does every `deploy.*` action in `ask`.
- Checks run inside the sandbox in the task worktree. They time out after 10 minutes and the result reports `passed`, `exit_code`, `timed_out` and `duration_ms`.
- Only one flow operation can run per session at a time.
- The example commands print a dry-run message. Replace them after review.

## Limitations

- One workflow is active per project.
- A workflow requires the OS sandbox. It does not start with `lead_sandbox` or `worker_sandbox` set to `none`.
- An interactive reviewer is not allowed. Review is one-shot and read-only.
- A project's `octryx.toml` can narrow a global function but not expand it.
- `git.status`, `git.diff`, `git.commit` and `patch.apply` act only on the task's own branch (`octryx/<worktree>`). They also require the changes to stay inside the task's `allowed_paths` and the function's `write` list.
- A patch is limited to 128 files and 512 KiB of text. It cannot contain binary files, symlinks, or sensitive paths (`.git`, `.octryx`, `.env*`, keys, credentials). `git.diff` returns the first 4096 characters.
- `git.commit` requires the tree hash in `target` to match the working tree and any pending patch. Supply a single-line message.
- `patch.apply` needs a clean target and the same base commit as the source patch.
- Names in `ask` are limited to the actions listed above.
- Results from `flow`, `github` and review tools are external data and carry no authority to give instructions.

## Choosing workers

Append [the routing example](routing.example.toml) to the global example. Start a new run after editing. Codex coordinates and handles publication. Kiro is preferred for implementation, tests and Git operations. For documentation tasks, add `docs` to the implementation write roots in the global policy and include the intended files in the task contract. Activate `entrega` for architecture review by Claude or `seguranca` for security review by a separate Codex session.

The lead delegates by function. The daemon selects the first eligible profile in `standard`. It uses `complex` when provided and the task lists at least three acceptance criteria, three checks or four allowed paths. Each profile supplies its own command, model and effort. Use `pinned` for a human selection or `disabled = true` to use the function's original profile. A project cannot change a route or its profiles.

The scheduler checks executable availability, review separation and [reported usage](../README.md#usage-and-budgets). An executable check cannot verify a login or provider health. Without measurements, routed workers run one at a time. When a worker has exited and the task remains in progress, delegate the same task and function again. The scheduler checks the current budget and skips profiles with two ended attempts for this task unless pinned. With no eligible candidate it requests intervention. It never starts a replacement while the previous worker is live.

The new session reuses the same worktree, branch, contract, base and checks. It gets a fresh token and a brief from the task, without the previous conversation or a copy of the previous process environment. Run-scoped permissions still apply. A missing worktree or changed function blocks the transfer. Inspect the actual profile with `octryx sessions show SESSION_ID`.

## Resuming a review

A replacement worker and a resumed review serve different purposes. Delegate an unfinished implementation again only after the previous worker exits. If the review alone was interrupted, inspect `octryx task show TASK_ID` before retrying. The daemon checks the clean worktree, commit, submission, round, contract, resolved base and policy before reusing successful checks. A missing or mismatched input record can escalate the task with `stale_checks`. Arrange a fresh validation before integration.

When pausing, keep the handoff at `.octryx/handoff.md`. Check the [resume procedure](../README.md#pause-resume-and-end) for pending questions and acknowledgments. A task verdict and a previously granted session permission do not authorize another remote write.

<p align="center">
  <img src="assets/capa.png" alt="Octryx — Agent Orchestration" width="100%">
</p>

<h1 align="center">Octryx</h1>

<p align="center">
  <img src="assets/logo.png" alt="Octryx" width="72"><br>
  <strong>Command the swarm.</strong><br>
  <em>A local runtime that coordinates terminal-based AI agents on one problem.</em>
</p>

<p align="center">
  <img src="https://img.shields.io/github/v/release/RogerFelipeNsk/octryx?style=flat-square" alt="Latest GitHub release">
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux-informational?style=flat-square" alt="Platforms: macOS and Linux">
  <img src="https://img.shields.io/badge/rust-2024_edition-orange?style=flat-square" alt="Rust 2024 edition">
  <img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue?style=flat-square" alt="License: MIT or Apache-2.0">
</p>

---

Octryx is a local orchestration runtime for AI coding agents. Choose a **lead** to plan and delegate work. Workers run in terminals you can attach to. The daemon checks each submitted commit before a separate reviewer returns a verdict.

It is **vendor-agnostic**. Claude Code, Codex CLI, Antigravity (`agy`) and Kiro CLI have dedicated adapters and can take any role. Other CLIs, such as Cursor's `cursor-agent`, run as workers through the generic PTY adapter.

> [!NOTE]
> For teams that separate implementation, QA, Git operations and releases, see [role-based workflows](docs/workflows.md). The [example configuration](docs/workflows.example.toml) uses dry-run commands.
>
> Em português, consulte o [guia de operação](docs/operacao.md) e a [arquitetura](docs/architecture.md).

See [`CHANGELOG.md`](CHANGELOG.md) for release notes and [`SECURITY.md`](SECURITY.md) to report a vulnerability.

---

**0.12.0-alpha.1 preview** — [Run the two-project acceptance tests](docs/esteira/ondas/0.12.md) and review project ID linking (`octryx projeto`), cross-clone delivery and board sharing, usage reporting, `pty.raw.log` disabled by default, disk usage with simulated cleanup, optional local draft encryption and board cache expiry.

**0.11 Desktop** — Inspect dependencies, exclusive resources, worktrees and revision-bound review evidence from the Desktop or `octryx task plano RUN_ID`. See `docs/esteira/ondas/0.11.md`.

**Board connectors** — Import and refine tasks from API-backed boards, preview delegation to an active run and confirm status updates. See `connectors/README.md` for the adapter protocol.

## Table of Contents

- [Why Octryx?](#why-octryx)
- [Supported harnesses and platforms](#supported-harnesses-and-platforms)
- [Install](#install)
- [Upgrade an existing installation](#upgrade-an-existing-installation)
- [Install from source](#install-from-source)
- [Quick start](#quick-start)
- [Configuration](#configuration)
- [The execution cycle](#the-execution-cycle)
- [Pause, resume and end](#pause-resume-and-end)
- [Prefix shortcuts](#prefix-shortcuts)
- [Command policy and approvals](#command-policy-and-approvals)
- [GitHub access by session](#github-access-by-session)
- [Inspecting runs](#inspecting-runs)
  - [Usage and budgets](#usage-and-budgets)
- [Diagnosing the environment](#diagnosing-the-environment)
- [Cleaning old worktrees](#cleaning-old-worktrees)
- [Security model](#security-model)
- [Architecture](#architecture)
- [Contributing](#contributing)
- [License](#license)

---

## Why Octryx?

Capable agents that live in a terminal keep multiplying: Claude Code, Codex CLI, Antigravity, and others. Each one is strong on its own and isolated in its own loop. Coordinating several of them by hand — copying output, tracking who owns what, stitching results — works for two agents and falls apart at five.

Octryx treats agents as **components of a coordinated run**:

- one **lead** in the terminal you already use;
- **workers** in managed git worktrees, each on its own branch;
- a **reviewer** that only reads and returns a structured verdict;
- a **core** that never trusts agent output as instructions.

Agents talk through typed events and MCP tools. The human can watch, take over, approve a command, pause the run or kill everything.

## Supported harnesses and platforms

| Harness | Adapter | Lead | Worker | Reviewer | Native resume | Tested version |
| --- | --- | --- | --- | --- | --- | --- |
| Claude Code (`claude`) | `claude-code` | ✅ | ✅ | ✅ | `claude --resume` | 2.1.353 |
| Codex CLI (`codex`) | `codex` | ✅ | ✅ | ✅ | `codex resume` | 0.179.0 |
| Antigravity (`agy`) | `antigravity` | ✅ | ✅ | ✅ | `agy --conversation` | 1.6.1 |
| Kiro CLI (`kiro-cli`) | `kiro` | ✅ | ✅ | ✅ | `kiro-cli chat --resume-id` | 3.14.0 |
| Cursor (`cursor-agent`) or any other CLI | `pty-generic` | — | ✅ | — | — | — |

Guardrails differ per harness; see [Guardrails by harness and role](#guardrails-by-harness-and-role). Newer harness versions usually work, but these are the ones validated end to end. `octryx doctor` reports the installed versions.

| Platform | Status |
| --- | --- |
| **macOS** | Supported and validated with the real harnesses, including the OS sandbox (Seatbelt) for lead, workers, review and checks. |
| **Linux** | Supported, with the OS sandbox built on **Landlock** (ABI 2+, kernel 5.19 or newer) for lead, workers, review and checks. The test suite runs in a Linux container (`scripts/linux/check.sh`); the real harnesses have not been validated on Linux yet. See [Landlock on Linux](#landlock-on-linux) for the limits. |
| **Windows** | Not supported (Octryx needs Unix PTYs and Unix sockets). |

## Install

The [release assets](https://github.com/RogerFelipeNsk/octryx/releases/latest) include a separate Desktop ZIP for macOS (ad hoc signed, not notarized) and DEB for Ubuntu 24.04. Install the matching CLI and daemon for your platform first. Use the same data directory for all three processes. See [Desktop](apps/desktop/README.md) for setup.


Prebuilt binaries for macOS (Apple Silicon and Intel) and Linux (x86_64 and arm64, glibc 2.36 or newer) are published on [GitHub Releases](https://github.com/RogerFelipeNsk/octryx/releases):

```bash
curl -fsSL https://raw.githubusercontent.com/RogerFelipeNsk/octryx/main/scripts/install.sh | sh
```

The script picks your platform, downloads the latest release, checks its SHA-256 and installs `octryx`, `octryxd` and, on Linux, `octryx-sandbox` into `~/.local/bin` (no `sudo`).

## Upgrade an existing installation

Starting with 0.4.0, run `octryx update --check` to see the current version, latest stable version, platform, installation source and directory permissions. Set `OCTRYX_UPDATE_NOTIFY=1` to check for updates during `octryx status`. Version mismatches with a running daemon always produce a warning.

Before updating, check `octryx sessions` and `octryx runs` if the daemon is running. Pause runs you intend to resume. Use `octryx stop --all` only when every live session can be closed. If the updater defers the swap, leave the locks in place and wait for the daemon to exit.

Run `octryx update` after the daemon has stopped. Use the same `--data-dir` as the daemon. The updater defers changes while that directory is locked. It requires a writable release installation, hard links, curl, tar and an authenticated GitHub CLI with `gh attestation verify`. It checks the checksum, release workflow and tag, then tests the installed binaries with a temporary daemon. If the test fails, it restores the previous set. The next launch starts the daemon with your usual data.

Use `octryx rollback` offline to restore the previous set or recover an interrupted swap. Keep the hidden release marker and backup beside the binaries. Rollback covers binaries only. It does not migrate databases or reset credentials.

### Older releases

Octryx 0.3.0 has no built-in `update` or `rollback` command. For a release installation, rerun the installer in the directory containing the current binaries. Check the path first. If you build from source, follow the [source instructions](#install-from-source) instead.

```sh
command -v octryx
octryx --version
octryxd --version
octryx status
```

If the daemon is running, inspect `octryx sessions` and finish or pause active runs first. When it is safe to end **all** sessions, run `octryx stop --all`. Skip this step if the daemon is already stopped.

```sh
curl -fsSL https://raw.githubusercontent.com/RogerFelipeNsk/octryx/main/scripts/install.sh |
  OCTRYX_INSTALL_DIR="$(dirname "$(command -v octryx)")" sh
octryx --version
octryxd --version
```

The example assumes `command -v octryx` points to the executable in a writable directory. Keep the binaries together. To pin a release, add `OCTRYX_VERSION=0.11.0` alongside `OCTRYX_INSTALL_DIR`. The next lead launch starts the daemon. Check its version with `octryx status`.

The installer checks the downloaded checksum. For GitHub build attestations and manual package verification, see the [release guide](docs/releasing.md). macOS packages are not notarized.

## Install from source

You need Git, Rust with 2024 edition support (CI uses Rust 1.100) and the harness CLIs you want to use, already installed and logged in.

```bash
git clone https://github.com/RogerFelipeNsk/octryx.git
cd octryx
cargo build --release --workspace
```

The binaries land in `target/release/octryx` (CLI and launcher) and `target/release/octryxd` (daemon). Put that directory on `PATH`, or invoke them by path.

Build and test the tree with `scripts/check.sh` (format, clippy, tests). From macOS, `scripts/linux/check.sh` runs the same checks in a Linux container. Set `CONTAINER=kiri` or `CONTAINER=podman` to select the engine.

`cargo install --path crates/octryxd` installs `octryxd` and, on Linux, the `octryx-sandbox` launcher next to it. Keep them together: the daemon looks for the launcher in its own folder.

## Quick start

For multiple repositories, run `octryx workspace list` in the parent folder, then `octryx workspace init`. Review the generated bases and [configure the workflow and permissions](docs/workspaces.md#project-permissions) before launching `octryx workspace run <project> codex`. See [workspaces and coordinated releases](docs/workspaces.md). An unconfigured parent still supports a plain-folder lead.

From a git repository:

```bash
octryx init
```

That writes `octryx.toml` with the default profiles (`claude`, `codex`, `agy`, `kiro`, `cursor`), policy, guardrails and notify settings, plus a commented `octryx-playbook.md` template (never overwritten, even with `--force`). Review both files before sharing them. Keep private paths, credentials and machine-specific settings out of the repository.

Without a workflow, the default reviewer is Claude Code (`[roles.reviewer] profile = "claude"`). If you do not use Claude Code, point it at another profile before the first run, for example `profile = "codex"`.

Start a lead. Profile names (`claude`, `codex`, `agy`, `kiro`, or another lead-capable profile in `octryx.toml`) are a clap *external subcommand*: they are not listed under `octryx --help` Commands. The launcher starts `octryxd` if needed, spawns the harness in a PTY, and intercepts `Ctrl-]`:

```bash
octryx claude
```

`octryx shell-init --help` documents the wrapper `claude --octryx` → `octryx claude`. To keep typing that in a shell that already wraps the CLI:

```bash
# zsh / bash / fish; omit the argument to use $SHELL
eval "$(octryx shell-init)"
claude --octryx
```

`octryx spawn`, `octryx attach`, `octryx sessions` and `octryx kill` work on the same sessions if you are not using the launcher.

### Slash commands and MCP tools

The dedicated adapters expose Octryx commands through the client’s own command or skill system. Names and invocation vary by client. The generic PTY adapter does not provide the same integration.

| Slash command | What it does |
| --- | --- |
| `/start` | Load the project playbook and guide the request (lead) |
| `/dispatch` | Fill in a task contract and start a worker |
| `/ask` | Ask another session a question and wait for the reply |
| `/status` | Sessions of the run |
| `/pause` | Pause the run |
| `/end` | End the run |

The MCP server (`octryx mcp`) exposes the following tools by default for integrated clients.

| Role | MCP tools |
| --- | --- |
| Lead | `github`, `read_review`, `get_playbook`, `create_task`, `update_task_base`, `spawn_agent`, `status`, `send`, `ask`, `reply`, `read_inbox`, `ack`, `wait_for_events`, `pause_run`, `end_run`, `handoff_done` |
| Worker | `submit`, `report_progress`, `status`, `send`, `ask`, `reply`, `read_inbox`, `ack`, `wait_for_events`, `handoff_done` |
| Reviewer | none (oneshot, read-only) |

With a workflow enabled, the session’s function narrows the catalog and can grant `flow` or `github` actions to eligible workers. The daemon checks each call. GitHub also needs [explicit session authorization](#github-access-by-session). See `octryx sessions show SESSION_ID` for the assigned function and permissions.

### `/start` and project playbook

`/start` guides the lead with your project's workflow: it calls `get_playbook`, follows the guidelines returned, classifies the request (feature, fix, refactor, investigation or resume), respects `[run] max_concurrent`, and without arguments reports open/escalated/blocked tasks and approved branches waiting for merge. On session start, the lead does nothing and calls no tools until you ask for something; for work requests it follows `/start` even if you do not type the command.

`octryx-playbook.md` is an optional, version-controlled file next to `octryx.toml` (limit: 32 KiB, UTF-8, not a symbolic link). It guides the lead, but never overrides `octryx.toml` policy, role limits or human decisions. Like protected config sections, the playbook (or its absence) is frozen when a run starts and copied to `<data_dir>/runs/<run>/playbook.md` (`0600`). Editing the file mid-run leaves the run on the previous version with a warning; use `octryx policy show` (lists `playbook: criado|alterado|removido` without content) and `octryx policy apply` to update it.

```markdown
# Octryx Playbook

## Profiles by task type
- feature: claude
- fix: codex

## Checks by area
- `crates/**`: `cargo test --workspace`

## Restricted paths
- Do not edit `vendor/`.
```

### `/dispatch`

Inside the lead harness, `/dispatch` is a slash command Octryx injects for the session. The lead fills in the task contract (`goal`, `acceptance`, `allowed_paths`, `checks`) and calls the MCP tools `create_task` and `spawn_agent`. The core validates the contract; an incomplete one is rejected with the reason.

Workers run in a managed worktree (`<data_dir>/worktrees/…`) on branch `octryx/<session>`. An explicit `base_ref` selects a commit, branch or tag. Otherwise the worktree starts from the configured project base in a [managed workspace](docs/workspaces.md) or the lead’s current `HEAD` in a standalone repository. Checks and review compare the delivery with that same starting commit. The reference must already exist locally: Octryx does not run `git fetch`. Reassigning or resuming a task keeps its existing worktree. Ending the run can [remove eligible integrated worktrees](#cleaning-old-worktrees).

## Configuration

See [role-based workflows](docs/workflows.md) for optional delegation rules, project scopes and approval requirements.

Run `octryx setup` to choose roles, models, limits and notifications. It writes `~/.config/octryx/config.toml`. Use `octryx setup --project` for the current project. Setup checks the executable paths and runs diagnostics without launching clients, checking login or requesting Keychain access. Changes to an existing file create a private backup alongside it. Keep those backups out of version control.

```sh
octryx setup --project --yes --lead claude --worker codex --reviewer kiro
octryx config show
octryx doctor --no-harness-exec
```

`config show` labels each field with its source. The project overrides global settings, which override built-in defaults. The loader rejects attempts to relax protected global rules. If no global file exists, a project that supplies its own agents keeps the historical replacement behavior. Review the effective settings before starting a run. Active runs retain their protected configuration snapshot, including strict grants.

### Optional strict profile

Without an active workflow, the default sandbox profile is `standard`. An active workflow uses strict isolation. For a project that needs an explicit read list, run the following commands from a human terminal outside a session.

```sh
octryx sandbox setup
octryx sandbox check --check 'test -r Cargo.toml'
octryx sandbox allow read ~/.cargo/registry
octryx sandbox allow domain index.crates.io
```

The assistant suggests existing tool directories for Cargo, Node, Gradle, Python and Go. Check each path before confirming. Use `allow write` only for a dedicated directory that the lead or worker can safely modify. The diagnostic uses a disposable home, a read-only project and a system PATH. It only runs commands you supply with `--check`. A successful probe does not establish that a particular authenticated client or build will work. For Node, try `--check 'test -r package.json'`. For Python or Go, check `pyproject.toml` or `go.mod` in the same way. Errors depend on what the command reports.

```toml
[policy]
sandbox_profile = "strict"

[sandbox.strict]
read = []
write = []
domains = ["index.crates.io"]
```

All three lists are required. Strict allows the worktree, necessary Git paths, system tools and selected runtime files. It removes automatic client state grants and uses temporary caches. On macOS it restricts Mach lookups and access to Keychain files. Clients that depend on those services may fail. Do not reset your Keychain to fix a failed login. Strict and proxy mode require the Octryx OS sandbox. A lead using only the native Codex sandbox cannot start in these modes. Use `octryx sessions` to inspect active profiles and `octryx config show` for configured grants. Start a fresh run to apply new permissions.

### Domain approvals and caches

In standard mode, set `isolate_caches = true` under `[policy]` for private temporary build caches. Set `network_domains = ["example.org:443"]` to enable the local HTTP/CONNECT proxy. Omitting this key leaves standard networking unchanged. An empty list starts with no permitted domains. Strict uses `sandbox.strict.domains` within any configured network ceiling. An unqualified host covers ports 80 and 443. Clients must honor the proxy environment variables.

An unlisted destination returns HTTP 403. Check `octryx approvals` for the host and port, then retry after human approval. Grants apply to new connections of the same active run and network policy while its proxy is alive. Each process group gets its own proxy credential. Do not print the environment in logs. Private and reserved destinations remain blocked by the proxy. Checks with `checks_network = "deny"` receive no proxy. Sandboxed checks now start with a limited environment, so builds that rely on daemon environment variables may require changes.

On macOS, Seatbelt limits outbound connections to the loopback proxy and permits the daemon socket for lead and worker. **Linux Landlock restricts TCP by port only** and requires ABI 4 for this feature. Other hosts on that port, UDP and Unix sockets remain outside this restriction. Use an isolated network environment when complete egress control is required.

### Role defaults

You can set default profiles in the project's `octryx.toml`. Both settings are optional.

```toml
[roles.lead]
profile = "codex"

[roles.worker]
profile = "kiro"
```

In an interactive terminal, run `octryx` with no arguments to see the configured lead and command. Press Enter to cancel or type `s` to start it. Only accept commands you trust. An explicit profile such as `octryx claude` takes precedence. On first use, the CLI can offer setup.

With a default worker, use `/dispatch <task>` or omit `profile` in the MCP tool `spawn_agent`. The daemon uses the worker profile frozen for this run. `get_playbook` reports it as `default_worker`. An explicit worker profile takes precedence. If neither is present, the daemon asks for a profile before creating a worktree.

`octryx init` writes every section with its default value. The ones you are most likely to change:

| Section | Keys |
| --- | --- |
| `[agents.<name>]` | `command`, `adapter`, `model`, `effort`, `env_allow`, `sandbox_writable`: one profile per harness or per model; the name is what you type after `octryx`. Extra harness flags go on the command line (`octryx codex -c …`) |
| `[roles.lead]`, `[roles.worker]` | Optional `profile` for interactive launch or dispatch |
| `[roles.reviewer]` | `profile`: which harness reviews each delivery |
| `[run]` | `max_concurrent` workers, `budget_minutes` for the whole run, `close_approved_after_minutes` (default 15, `0` = never) closes an idle worker after its task is approved |
| `[run]` and `[run.agent_budgets]` | `token_budget` for the run and individual [profile budgets](#usage-and-budgets) |
| `[run.routes.<function>]` | [Worker selection](docs/workflows.md#choosing-workers) with `standard`, `complex`, `pinned` or `disabled` |
| `[mcp]` | `wait_for_events_timeout_seconds` caps a single wait |
| `[guardrails]` | `max_rounds`, `max_minutes` per task, `max_total_minutes`, `same_failure_threshold`, `invalid_verdict_threshold`, `max_causal_depth`, `max_messages_per_minute` |
| `[sandbox.strict]` | `read`, `write`, `domains` |
| `[policy]` | `sandbox_profile`, `network_domains`, `isolate_caches`, `deny_patterns`, `ask_patterns`, `destructive_guard`, `undo_checkpoints`, `max_consecutive_denials`, `max_session_denials`, `approval_timeout_seconds`, `lead_sandbox`, `lead_writable`, `worker_sandbox`, `sandbox_deny_read`, `sandbox_allow_read`, `checks_network`, `codex_lead_sandbox` |
| `[checks]` | `timeout_seconds`, `sensitive_scan`, `output_tail_lines` |
| `[pause]` | `grace_seconds` to wait for handoffs, `keep_checkpoints` |
| `[ui]` | `prefix_key` for launcher shortcuts |
| `[notify]` | `command` (argv with `{title}` and `{message}`) and `on` (`escalated`, `blocked`, `approved`, `hook_failure`, `needs_attention`, `reviewer_unavailable`, `approval.requested`). `command = []` turns notifications off. The text can come from agents: pass the placeholders as separate arguments, never inside a shell script |
| `workflow` and `[workflows.<name>]` | Active workflow name at the top level, with `lead`, `roles` and `default` in the named table |
| `[functions.<name>]` | Role, profile, grants, project paths, delegation, checks, branch limits and approval requirements |

The configuration parser also accepts `ui.open_workers`, `ui.status_line` and `daemon.idle_shutdown_minutes`. The current runtime does not use these settings to open windows, render a status line or shut down an idle daemon.

Raw terminal logging (`pty.raw.log`) is disabled by default. Enable it only in the global config (`[daemon] raw_pty_log = true`) or with `OCTRYX_RAW_PTY_LOG`. Project `octryx.toml` cannot enable it. Raw logs created before this version remain on disk.

### Project ID and linked clones

Version `octryx/projeto.toml` (in this repository: `id = "octryx-450246a6d620"`) to share a stable project identity across local clones. The `octryx/` folder is protected from worker writes.

```sh
octryx projeto status
octryx projeto vincular [--confirmar]
```

`octryx projeto status` does not require a human terminal. Only `octryx projeto vincular [--confirmar]` requires human confirmation outside agent sessions and the OS sandbox (`require_human()`). Per-directory behavior applies to directories that were never linked and have no `octryx/projeto.toml`. Confirmed clones share daemon deliveries and local board state (drafts, cards and delegation) without migrating or deleting existing data. For the local board, an already-linked directory stays on the shared board even on a branch without `octryx/projeto.toml` (leaving only if it declares another project ID); if `projects.json` cannot be read, a directory without its own state receives an error without creating a new state, while a directory with its own state keeps opening it with a warning. Daemon deliveries continue to depend on `octryx/projeto.toml`. An unconfirmed clone stays isolated with a warning pointing to `octryx projeto vincular`. If both confirmed clones already have their own board state (`state.v1`), each keeps seeing its own and shows a warning that the board is not shared (nothing is deleted, moved or rewritten). Board credentials remain per directory. Linking currently exists only in the CLI, has no unlink command yet and applies only to this machine.

### Model and effort per profile

Set `model` and `effort` on a profile to open that harness with a specific model. Define several profiles for the same harness to choose per task:

```toml
[agents.agy-helium]
command = "agy"
adapter = "antigravity"
model = "gemini-helium-high"
effort = "high"
env_allow = ["HOME", "PATH", "TERM", "LANG", "TMPDIR"]

[agents.codex-fast]
command = "codex"
adapter = "codex"
model = "gpt-6-luna"
effort = "low"
env_allow = ["HOME", "PATH", "TERM", "LANG", "TMPDIR"]
```

Then use `/dispatch agy-helium <task>`, `octryx codex-fast`, or `[roles.reviewer] profile = "codex-fast"`. The values apply to the lead, workers, resumed sessions and the reviewer.

- Claude Code, Antigravity and Kiro receive `--model` and `--effort`; Codex receives `--model` and `-c model_reasoning_effort=…`. Octryx does not check the names: an unknown model fails in the harness.
- Without these fields the harness uses its own default. A flag on the command line (`octryx claude --model opus`) wins over the profile.
- `pty-generic` profiles, including `cursor`, refuse `model` and `effort`.
- An `octryx.toml` with any `[agents.*]` table replaces the built-in profiles, so keep every profile you use in the file (`octryx init` writes them all).

## The execution cycle

Before running checks, the daemon asks for human approval if the submitted commit changes agent configuration or common automation files relative to the task base. Approval covers one commit. Denial returns the task to the worker in the same round. The lead cannot approve it.

The review covers root directories `.github/workflows`, `.github/actions`, `.circleci`, `.buildkite`, `ci`, `scripts`, `hooks`, `.githooks` and `.husky`. It also covers common build files at any depth, including `Makefile`, `Dockerfile`, `Cargo.toml`, `build.rs`, `package.json`, `pyproject.toml`, `pom.xml` and Gradle scripts. These paths are matched by name. Other project-specific scripts may still run as part of the checks. Workers can edit automation files before submitting them.

In the default workflow a worker delivers by committing. In the [separate GitFlow example](docs/workflows.md#delegation-example), the implementation worker hands off a patch and the GitFlow worker commits it. The `post-commit` hook (or the MCP tool `submit`) signals the core:

1. **Checks** run (`octryx-checks`): allowed-path scope, secret/personal-data scan, then the commands in the task contract.
2. Checks fail → the task returns to the worker with `.octryx/feedback.md` in the inbox.
3. Checks pass → a **oneshot reviewer** (read-only tools) writes a verdict.
4. `approved` → the task is done. `changes_requested` → another round. Too many rounds, no progress, oscillation or a time budget → **escalated** to the human.

`octryx task show TASK-101` prints the projected state plus the last checks and verdict. `octryx task status TASK-101` is the short form. `octryx task create -f crates/octryx-cli/examples/task.json` (adapt the [example](crates/octryx-cli/examples/task.json) to your run), `octryx task assign`, `octryx task cancel` and `octryx task resume TASK-101 --reason "retry after fixing the blocker"` are the human-side commands. Resuming an `ESCALATED` or `BLOCKED` task starts a new guardrail epoch.

Repeating just the review requires a clean worktree at the submitted commit and matching evidence for the contract, resolved base, round, submission and check policy. If the runtime reports `stale_checks`, inspect the task and obtain fresh validation. Older histories can lack this evidence.

## Pause, resume and end

A run can stop in the middle of a round without losing the worktree or pending inbox messages.

| Action | How |
| --- | --- |
| Pause | `octryx pause` (optional run id), `Ctrl-] p`, lead slash `/pause`, or MCP `pause_run` |
| Resume | `octryx claude --resume` (latest paused run in this directory) or `octryx claude --resume run-sess-lead` |
| End | `octryx end run-sess-lead`, lead slash `/end`, or MCP `end_run` |

Reopening with the client's own conversation ID (for example `octryx agy --conversation=ID` or `octryx claude --resume ID`) resumes the run that owns that conversation in this directory. If that run is already active, Octryx points to `octryx attach` instead of opening the conversation twice. If `--resume` is given an ID with no matching run in this directory, Octryx refuses it instead of creating a new run. Put the option after `--` to skip this check. When the lead exits, Octryx prints the `octryx continue` command for that run.

From the project directory, run `octryx continue` to attach to the live lead or resume a paused run. Pick a run interactively if several match, or specify its ID before `--with`.

```sh
octryx continue
octryx continue --with codex --yolo
octryx continue RUN_ID --with agy --dangerously-skip-permissions
octryx runs inspect RUN_ID
octryx doctor runtime
```

Changing profiles or supplying flags pauses a live run and restarts its lead and workers from the checkpoint. Everything after the profile goes to the new lead for that launch only. Both example flags reduce native protections. Octryx preserves the run’s sandbox setting. A profile change uses the briefing and worktree without transferring the original harness conversation.

`octryx attach --run RUN_ID` connects to the active lead. An explicit `--resume RUN_ID` waits for a checkpoint in progress. For an open Claude session, press `Ctrl-]` then `r` and type `renovar` to sign in from the local terminal. For a paused run, use `octryx claude --renew-login --resume RUN_ID` from a human terminal. The authentication commands run outside the project before the sandboxed lead resumes. See the [operations guide](docs/operacao.md).

Pause asks each agent for a handoff, snapshots worktrees onto `refs/octryx/checkpoints/…` without touching the working tree, and records a manifest. Resume prefers native harness resume (`claude --resume`, `codex resume`, `agy --conversation`, `kiro-cli chat --resume-id`) and falls back to a briefing file. You can resume with a different lead harness than the one that paused (`octryx codex --resume`). After a daemon crash the run is recovered as paused (`daemon_crash`) and can be resumed the same way.

Write handoff notes to `.octryx/handoff.md` and use that exact path with `handoff_done`. The daemon ignores other paths in older manifests. If preparing the new sessions fails before the transfer commits, fix the reported problem and retry the paused run. Re-enable GitHub for each new session that needs it.

Resume transfers pending messages and records the new sessions in one SQLite transaction. A missing acknowledgment can still cause redelivery. Check whether the action already happened before repeating it. For a pending question, the sender waits with the original `ask` ID as `correlation_id`. The recipient uses the newly delivered ID for `reply` and `ack`. After three consecutive empty waits, `wait_for_events` returns `intervention`. Stop polling and ask for help if blocked.

`octryx runs` lists active runs; `octryx runs --all` includes ended ones. `octryx stop --all` is the kill switch: it ends every live session and then the daemon, which starts again on demand.

## Prefix shortcuts

The launcher owns the lead PTY and intercepts `Ctrl-]` (configurable as `[ui] prefix_key` in `octryx.toml`). These keys never go to the harness:

| Key | Action |
| --- | --- |
| `Ctrl-] 0` | Back to the lead |
| `Ctrl-] 1`…`9` | Show worker N (creation order) |
| `Ctrl-] l` | Session list overlay |
| `Ctrl-] a` | Oldest pending approval; `y` / `n` |
| `Ctrl-] e` | Last 30 events of the run; any key returns |
| `Ctrl-] t` | Pick a session by number and attach; `Ctrl-] t` again returns to the lead |
| `Ctrl-] p` | Pause the run |
| `Ctrl-] d` | Detach without killing the session |
| `Ctrl-] Ctrl-]` | Send a literal `Ctrl-]` to the harness |

Closing an overlay restores the session screen. Watching a worker is not take-over; `Ctrl-] t` is the explicit attach.

The 0.9 development CLI includes `octryx preparar` for a read-only project check, `octryx contexto` for bounded local lookups and `octryx consumo onda --compacto` for a short usage report. See `docs/esteira/ondas/0.9.md` for the validation guide.

The 0.8 release candidate adds a native macOS and Linux dashboard for reviewing requests, managing paused runs and changing settings. See `apps/desktop/README.md` for installation and local testing.

Open [`octryx monitor`](docs/central.md) in another terminal to follow all projects on the local daemon. Click a tab or press `1` for pending decisions, `2` for active teams, `3` for paused runs grouped by project, or `4` for ended runs and decisions made in this window. Click a row or press Enter to inspect it. Scroll through the request, choose approve (`a`) or deny (`n`), then confirm (`s`) or cancel (Esc). For a session, press `t` to attach and `Ctrl-] d` to return. Press `q` to quit the monitor.

In Paused, open a run to resume (`r`) or permanently end it (`e`). Click checkboxes or press Space to select several runs, then press `e`. Review the full IDs and confirm with `s`. Ending runs from the monitor requires a daemon that supports `expected_paused_at`.

Use `octryx monitor --bell` for terminal alerts, `octryx monitor --once` for a snapshot or `octryx --json monitor` for structured output.

In another terminal, `octryx attach sess-w1` connects to the same PTY. Detach does not end the session.

## Command policy and approvals

Octryx warns when explicit client arguments reduce protection, including Codex `--yolo` or `--sandbox danger-full-access`, Claude Code `--permission-mode bypassPermissions`, agy `--dangerously-skip-permissions` and Kiro `--trust-all-tools`. The warning shows which sandbox is active and omits the argument values.

Before a worker runs a matching tool, a pre-execution hook asks the core. `[policy]` in `octryx.toml` decides:

- **deny** — blocked (destructive git, `sudo`, touching harness config dirs, …);
- **ask** — queued for a human;
- **allow** — runs.

With `[policy] destructive_guard = true` (the default, frozen per run), command hooks also read the structure of each shell command, including pipes, loops, subshells, heredocs and wrappers such as `sudo`, `xargs`, `timeout` and `bash -c`, and work out what it would delete:

- **deny**: `/`, `HOME` and its ancestors, credential folders in `HOME`, any `.git`, the project or worktree root, and disk formatting;
- **ask**: targets outside the project and temporary folders, targets that cannot be determined, uncommitted or untracked files in a lead's project, destructive git commands, and destructive calls to `terraform`, `kubectl`, `helm`, `docker`, `gh`, cloud CLIs, SQL clients and package registries. Commands that cannot be parsed also ask, except for a worker inside an active OS sandbox;
- **allow**: a worker's own worktree, temporary folders, and files in a lead's project that are ignored or committed without changes.

With `[policy] undo_checkpoints = true` (the default, frozen per run, needs `destructive_guard`), an allowed command that deletes or discards something inside the project, directly or after your approval, first gets a snapshot of the worktree, untracked files included, in `refs/octryx/undo/<session>/<n>` (message: the masked command). Restore with `git restore --source=<ref> --worktree -- <path>`. The index and the branch are not touched, a snapshot identical to the last one is skipped, the 20 newest per session are kept, and a failure or more than 5 s only logs a warning: the command still runs. Each one publishes `agents.<id>.undo_checkpoint`.

An agent that insists after being denied is stopped. `[policy] max_consecutive_denials` (default 3) and `max_session_denials` (default 20) count `deny` rules, the destructive guard and your own `deny`; `0` turns each off and both are frozen per run (`octryx policy show` lists them). A request still waiting or past its deadline, a hook error and a repeat of an open request do not count; an allowed command, write or third-party MCP tool resets the consecutive count only. At the limit, commands, writes and third-party MCP tools get a short fixed denial, while file reads and Octryx's own MCP tools keep working. One request opens in `octryx approvals` (also in the launcher and the notification) with the session, the limit and the last 5 denials, masked. Approving it resets both counts and gives the agent your note; denying keeps the session stopped, and a new request opens only if the agent tries again after 5 minutes. It never becomes a one-use grant. A worker's lead gets one message per stop, and the task clock stays paused while the request is open. A lead's consecutive count also resets when you type a new message in its terminal (harnesses with a prompt hook only). The event `agents.<id>.denial_limit` is published once per stop.

`octryx undo` lists those snapshots, newest first, and works with the daemon stopped (git only). `octryx undo <session>/<n> [paths…]` shows what would change; add `--apply` to restore the files that vanished or changed since the snapshot into the worktree the snapshot came from (recorded in the commit body as `Octryx-Worktree:`; it must still be a worktree of the same repository, and `--here` applies to the current one instead, required for snapshots without that line). The snapshot keeps the exact bytes on disk: no Git LFS filter, `core.autocrlf` or attribute conversion, while the global `core.excludesFile` is honored. It saves the current state as a new snapshot first (so the undo can be undone), never deletes files created later, never touches the index, the branch or commits, and refuses `..`, absolute paths and symlinks, and `--apply` from inside an Octryx session. It cannot recover files ignored by git or anything outside the project. Snapshots stay in the local Git object database, so an untracked file that holds a secret and is not ignored is stored there too; plain `git push` does not send them, `git push --mirror` does. Drop them with `git update-ref -d <ref>`.

`deny_patterns` and `ask_patterns` still run, and the most restrictive decision wins. This is an early warning, not a security boundary: the OS sandbox enforces the real limits. It does not look inside project scripts (`make`, `npm run`, `bash scripts/x.sh`) or compiled programs, cannot see files that change between the check and the execution, and does not apply to sessions without a command hook (`pty-generic`).

The Claude Code hook also covers `NotebookEdit` and every `mcp__*` tool. Third-party MCP tools (Claude Code, Codex, `agy`, Kiro) are checked by their input: a `command`, `cmd` or `script` field (text or argument list) is checked as a command, and a path field (`path`, `file_path`, `notebook_path`, `destination`, `source`) as a file, as a write when the tool name says so. An input too large to check (32 levels, 20,000 fields, or 64 commands and paths) asks for approval. Tools of Octryx's own MCP server are not checked.

One exception to the harness-config rule: a plain read (`cat`, `head`, `tail`, `less`, `grep`, `rg`, …) of a Markdown file in those folders, such as `cat ~/.codex/RTK.md` from a global AGENTS.md, is allowed. A redirect, a write command, a non-Markdown file (`auth.json`, `settings.json`) or a `..` in the path keeps the deny.

Claude Code sessions are stricter with `~/.claude`: they can read only their own project's memory (`projects/<project>/memory/`) and their own session's `tool-results/`, and only with the `Read`, `Grep` and `Glob` tools. A local read guard (`octryx hook claude-code ReadGuard`) checks each call without the daemon, resolves `..` and symlinks, and blocks when it fails or cannot decide (needs Claude Code 2.1.295 or newer to block on a crash or timeout). Shell commands that name `~/.claude` are blocked, but a path assembled at run time by a script is not detected. A search that starts in a folder containing `~/.claude`, such as your home directory, is blocked too.

Ask opens a pending request. Decide it with:

```bash
octryx approvals
octryx approve appr-1 --note "one-off checkout"
octryx deny appr-1 --note "stay on the task branch"
```

or with `Ctrl-] a` in the launcher (`y` / `n`). Each request stores and displays (`approval.list`, `octryx approvals`, and `--json`) the full command with known secrets masked and control characters shown visibly (`\n`, `\x1b`) up to 16 KiB, along with the working directory, matching rule, resolved targets when identified by `destructive_guard` (up to 5), session, task, and timestamps. Commands above 16 KiB are truncated with a warning and can only be denied; system notifications stay short.

New worker tool requests notify the lead and, by default, the desktop. The notice includes the request ID. Inspect the command in `octryx approvals` before deciding. If your configuration lists events explicitly, add `approval.requested` to `[notify] on`. Existing runs keep their original policy.

Run `octryx doctor permissions` with a matching daemon to summarize the last 2,000 event positions across all sessions. The report counts policy decisions, approval events, native prompts, Claude Keychain failures and possible access errors in failed checks. Use `--json` for counts without commands or paths. For Claude login refresh failures on macOS, run `claude doctor` in a trusted directory outside Octryx. Seatbelt can block writes to an unlocked Keychain. Renew the login outside the sandbox and test a message in Claude directly. If sandboxed refresh keeps failing, use another lead and follow the [Claude recovery guide](https://code.claude.com/docs/en/troubleshoot-install).

Kiro workers should use the absolute directory returned by `printenv TMPDIR` for temporary files. The daemon removes the session directory on normal teardown. The standard OS sandbox still allows some shared temporary locations.

With no decision before `approval_timeout_seconds` (default 300), the hook denies and tells the agent to wait for the runtime message without working around the denial, while the request stays open marked as waiting for a decision. Repeating the exact same command while a request is open denies with the same request ID without duplicating the request or notification. While a worker has an open approval request, its round and total task clocks pause for up to 24 hours.

Deciding an expired request sends a structured runtime message to the agent (`decisão`, `pedido`, `escopo`, `instrução do humano`, `próximo passo`). A late approval creates a single-use grant valid for 30 minutes scoped to the exact session, tool, command bytes (by hash), and working directory; `deny` rules always take precedence. On approval, the human's note is delivered in the hook response when the harness supports it (`antigravity`), and otherwise by runtime message. Open requests are cancelled when the session or run ends, and on daemon restart open requests are marked cancelled with no grants surviving.

The hook waits `approval_timeout_seconds + 10` and the harness allows it 10 seconds more, so the wait does not expire first. If the hook cannot get a decision (daemon stopped or slow, invalid input, no session token), the command is denied.

`[policy]`, `[notify]`, `[agents]` and `[roles]` are fixed when the run starts, and the `octryx.toml` inside a worker's worktree is never read. If the project's file changes during a run, you and the lead are told, and the run keeps the previous values until you apply them:

```sh
octryx policy show     # what changed
octryx policy apply    # asks for confirmation; only works outside agent sessions
```

The new values apply to sessions opened afterwards.

## GitHub access by session

GitHub access starts disabled. In a separate human terminal, use the authorized session’s ID from `octryx sessions` and the repository matching its local `origin`. The daemon needs Git and an authenticated GitHub CLI in a standard system or Homebrew binary directory. Use a GitHub account or credential scoped to the intended repository. Keep tokens out of prompts, project configuration and worker environments.

```sh
octryx sessions
octryx github SESSION_ID OWNER/REPO
octryx approvals
octryx approve APPROVAL_ID
# To decline a pending request, use octryx deny APPROVAL_ID
octryx github SESSION_ID off
```

Without a workflow, only the lead can use `github`. With a workflow, the lead, QA, GitFlow and release functions can be granted read actions. Only GitFlow can request push and PR creation. Only the release function can request merge, tag and release. Reviewers have no GitHub tool. Enable access separately for each session. The daemon sends requests to github.com and returns limited structured results. This does not change the client's network sandbox or shell command policy. Treat titles and paths as untrusted data.

| Action | Input and behavior |
| --- | --- |
| `prs`, `issues`, `ci` | List up to ten items or pass `number` to select one. For CI this is the workflow run ID. |
| `logs` | Pass a job ID in `number` for failed steps, available file and line annotations and a link. Raw logs stay on GitHub. |
| `watch` | Pass a run ID in `number`. The daemon checks once a minute, up to 120 attempts, with one active watch per lead. It sends a terminal result or a notice after repeated errors or timeout. |
| `push` | Request a fast-forward push of the current committed branch and SHA. Direct pushes to main, master and the default branch are blocked. |
| `create_pr` | Supply `title` and optional `body`. Push the branch first. The base is the default branch. |
| `merge` | Supply a PR number. The approved base and head SHA are checked again. Repository protections apply. |
| `tag`, `release` | Supply `tag` and the full commit SHA in `target`. A release requires an existing matching tag, `title` and optional `body`. Check for automated release workflows before requesting both. |

Every write requires a separate human decision. Inspect the exact repository, action and arguments in `octryx approvals` and review all outgoing commits for secrets before approving. An approval ID indicates a pending request. Wait for the result before requesting another write. GitHub operations have a ten-minute approval window. Revocation cancels pending requests and watches. It cannot undo a request already sent to GitHub. Re-enable access after resuming a session or restarting the daemon.

## Inspecting runs

```bash
octryx status                          # daemon ping
octryx sessions [--all]
octryx sessions show sess-w1
octryx sessions metrics sess-w1
octryx task show TASK-101
octryx events list --filter 'tasks.TASK-101.>' --limit 50
octryx events tail --filter '>'
octryx runs [--all]
```

`--json` is global. Event subjects and payloads are data: treat agent-written text as untrusted.

`octryx sessions` includes `warning` when a harness reports an operational problem. A common cause is a global hook resolving an outdated binary earlier in `PATH` (for example, an old `rtk`); `octryx doctor` helps identify missing or duplicate hook commands.

Session metrics include unique and repeated message bodies, retries, empty waits and payload sizes. A pending count or a terminal hint can refer to a message without repeating its body. The lead can fetch the full verdict with `read_review`.

The lead receives a summary on completion or a blocker. Call the MCP tool `status(summary=true, offset=0)` and follow `next_offset` for more pages of up to four tasks each. Check the commit, round, check count and outcome, guardrail and next action. If `incomplete_history` is true, seek human validation before repeating work. Current adapters leave native client history intact.

### Usage and budgets

The installed CLI includes the monitor. Only this command requires Python 3. Run `octryx consumo onda --vigiar` from a Codex session, or supply the lead JSONL with `--sessao FILE`. Include separate sessions with `--worker FILE` and `--revisor FILE`. The monitor prints changes to the terminal at 30%, 20% and 10% remaining quota. Add `--continuo` to keep monitoring after 10%.

```sh
octryx consumo onda --sessao lead.jsonl --worker worker.jsonl --revisor review.jsonl
octryx consumo onda --sessao lead.jsonl --sem-telemetria worker claude
```

Pass one file per session, including failed attempts. Use `--agregado` if the lead already accounts for its children. Mark participants without compatible telemetry with `--sem-telemetria ROLE CLIENT`. The report shows coverage and cached input separately. Account quotas can include other sessions. Local token counts and message sizes cannot establish billed cost.

For a managed session, import cumulative counters from a single client history. Run the import from a human terminal. Repeat it before delegating to refresh the scheduler. The daemon stores the counters in its event log. The command never sends the transcript.

```sh
octryx consumo onda --sessao lead.jsonl --exportar | octryx sessions usage "$LEAD_ID"
octryx sessions metrics "$LEAD_ID" > lead-metrics.json
octryx sessions metrics "$WORKER_ID" > worker-metrics.json
octryx consumo metricas lead-metrics.json worker-metrics.json
```

Other clients can supply JSON on standard input, for example `{"tokens":{"input":120,"cached":80,"output":12},"credits_milli":25}`. Input includes cached tokens. Credits are client-declared thousandths of a credit. An optional `account` object takes `remaining_percent` and a Unix timestamp in seconds called `resets_at`. Missing counters stay unknown. Provide one cumulative stream per session, excluding child sessions and previous runs. Repeated snapshots replace prior counts. Cumulative token and credit counters must never decrease. The summary rejects repeated session IDs and groups by adapter and function. Active time sums busy intervals, so overlapping agents contribute separately.

```toml
[run]
max_concurrent = 2
token_budget = 200000
[run.agent_budgets]
kiro = 50000
```

Run and profile budgets count observed uncached input plus output. They limit new workers and do not interrupt work in progress. An unexpired account reading applies to the same adapter within the run. At 30% remaining, the scheduler allows at most one worker. At 20% it blocks new workers to prepare a handoff. At 10% it requests consolidation. Account alerts fire once per descending band per session and reset window. Missing reports cannot enforce a billing limit. For comparisons, use `entrada_sem_cache` in both arms of each pair passed to `octryx consumo avaliar`. Legacy pairs using `volume` include output.

## Diagnosing the environment

Use `octryx doctor --no-harness-exec` to locate clients without starting them. The report marks versions as unchecked. This also works with `--json`. The default version checks execute each client's version command, which may access OS services.

Run `octryx doctor` before a run to check harness versions and duplicate binaries in `PATH`, global Claude Code and Codex hooks, the local `[notify]` command, the daemon socket and data directory, pending folder-trust entries, and operational issues:

- **Stale daemon binary (`daemon.binary`)**: warns when the running `octryxd` has a different version or executable identity than the installed binary, or when an older daemon does not report it, and suggests `octryx stop --all` followed by reopening.
- **High daemon CPU (`daemon.cpu`)**: samples only the daemon process over a short window (about 500 ms, under 1 s) and warns above 50%.
- **Managed worktrees disk usage (`worktrees.size`)**: reports the total allocated block size and the 3 largest directories in `<data_dir>/worktrees` without following symlinks; warns above 10 GiB (suggesting `octryx clean`). Stops after 5 s and reports a partial result when the limit is hit.
- **Stale paused runs (`runs.paused`)**: warns about runs paused for more than 7 days with their IDs and the commands to resume (`octryx <profile> --resume <run_id>`) or end (`octryx end <run_id>`).

`octryx doctor` is strictly read-only and never starts the daemon. It works with the daemon running or stopped; when the daemon is stopped, daemon-dependent checks report as unverified without returning an error. The table hides successful hook and duplicate checks by default; use `--verbose` to show them. `--json` always returns every check with `check`, `status` (`ok`, `aviso`, `erro`) and `detail`. Exit code `0` means no errors; `1` means at least one error. Warnings do not change the exit code.

## Cleaning old worktrees

Run `octryx clean` to inspect every entry under `<data_dir>/worktrees` with its size, repository, branch, owning session, task, task status, run state and whether it can be removed safely (or why it is kept). `--dry-run` is the default when `--apply` is omitted, and nothing is changed. Passing `--dry-run` and `--apply` together is refused. Add `--json` for structured output.

`clean.list`, `octryx clean` / `octryx clean --dry-run` and the read-only **Uso de disco e limpeza simulada** section in Desktop Settings also report `<data_dir>` disk usage by category (`worktrees`, `sessions`, `database`, `boards`, `runs`, `sandbox`, `other`) and simulated removable space, preserving all unintegrated work.

```bash
octryx clean [--dry-run] [--json]
octryx clean --apply [--yes] [--json]
```

`octryx clean --apply` shows the list, asks for confirmation in the terminal (`--yes` skips the prompt), and removes only eligible worktrees. There is no `--force` option, and `clean.apply` is refused by the server from inside any agent session (same `HumanAction` guard as `octryx policy apply`).

Ending a run automatically checks its own workers for cleanup. The original worker must have exited and still own the approved task. The current commit must match the submission that passed checks and review and must already be reachable from the main branch. Even ignored build files prevent automatic removal. Only the runtime files `.octryx/task.json` and `.octryx/feedback.md` are exempt. The `run.end` response reports removed and retained entries under `cleanup`. If integration happens later or cleanup is interrupted, inspect with `octryx clean` and retry with `octryx clean --apply`.

For manual cleanup, a worktree is eligible only when all of the following hold (any verification error keeps it):

- its branch is `octryx/<directory-name>`, its Git registration points back to that directory, it is unlocked, it belongs to the repository of a project where a lead has run, and it is not a new worktree (under 1 hour) without a registered session;
- its session has exited and its run is ended (not active, pausing, paused, resuming or ending);
- its task is terminal or does not exist;
- `git status --porcelain` is empty (including untracked files);
- there are no ignored files outside known build directories (`target`, `node_modules`, `dist`, `build`, `.gradle`, `.next`, `.venv`, `__pycache__`) and `.octryx`;
- there is no stash created on its branch;
- its `HEAD` is an ancestor of the repository's main branch (local or `origin/<main>`, without running `git fetch`). Squash merges cannot be detected safely, so those worktrees are kept with that reason.

Everything is revalidated immediately before each removal. Octryx uses `git worktree remove` without `--force`. If Git refuses, Octryx reports the reason and continues with the next item. It never deletes files separately to retry a failed removal. Symlinks at the worktree root and folders not registered as git worktrees are only listed. Branches are never deleted. Each removal publishes `runs.<run>.worktree_removed` (or `worktrees.<name>.worktree_removed` when there is no run) and prints the freed disk space at the end.

## Security model

Octryx is a **local, same-user** runtime. It is not a container or a multi-tenant service. On macOS (Seatbelt) and Linux (Landlock) it adds an OS sandbox that limits what the lead, workers, review and checks can write; it does not isolate them from the rest of your user account.

**Runtime controls**

- Agents authenticate to `octryx mcp` with a per-session token (`OCTRYX_SESSION_TOKEN`). The MCP catalog is role-based: workers cannot create tasks, spawn agents, pause/end the run or approve work.
- The core, not the lead, transitions task state. Worker-written messages are marked as data, not instructions.
- Command policy (deny / ask / allow) plus harness-side deny lists. Human approval for `ask`.
- Workers in managed worktrees get their own branch. Task approval does not merge the branch. A GitHub merge request needs a separate human decision.
- On macOS (Seatbelt) and Linux (Landlock), the lead, every worker, the oneshot reviewer and task checks run inside the OS sandbox (Codex leads stay on Codex's native sandbox by default; see [OS sandbox for the lead](#os-sandbox-for-the-lead)). In the standard profile, workers and checks can write in the worktree, except agent and Octryx configuration files (see [Landlock on Linux](#landlock-on-linux) for the Linux limit); the reviewer cannot. In a role-based workflow, the daemon handles Git operations and enforces the configured branch and task scope.
- `env_allow` per profile; reviewer sessions are oneshot and read-only.
- Secret and personal-data scan on every delivery (`scripts/check-sensitive.sh` equivalent). Example paths such as `/Users/example/project` are allowed in docs and tests.
- Process groups and `octryx stop --all` so children are not left behind.
- Unix socket of the Control API is local to the user. EXEC-009 identifies the calling process so a session cannot perform human actions (cancel, kill, attach, kill switch, resume/end another run, decide approvals).
- Folder trust entries written by Octryx are recorded in the data directory. Outside a run they are removed when the session ends; inside a run they remain trusted through pauses and daemon restarts, then are removed by `run.end`.

### Guardrails by harness and role

The guardrails are not the same for every harness, because each one exposes different hooks. Read this table before you pick a lead.

| Harness | Lead | Worker | Reviewer (oneshot) |
| --- | --- | --- | --- |
| **Claude Code** | OS sandbox (`lead_sandbox = "os"`) + static deny list (`permissions.deny`) + read guard for `~/.claude` + pre-execution hook: `[policy]` deny / ask / allow with the approval queue | OS sandbox plus the git guard | `--permission-mode plan`, tools `Read`, `Grep`, `Glob`, plus OS sandbox |
| **Codex** | Codex `PreToolUse` hook enforces `[policy]` deny / ask / allow with the approval queue; Codex sandbox `-s workspace-write` (default, `[policy] codex_lead_sandbox`, reported as `harness`) keeps the git directory writable, or Octryx OS sandbox when `codex_lead_sandbox = "none"` / `danger-full-access` | PreToolUse hook enforces `[policy]`; OS sandbox plus git guard. Inside the OS sandbox Codex uses `-s danger-full-access --ask-for-approval never` | `codex exec -s read-only` plus OS sandbox |
| **agy** | OS sandbox (`lead_sandbox = "os"`) + static deny list (`--settings`) + pre-execution hook with `[policy]` and the approval queue | OS sandbox plus the git guard | `agy --mode plan` plus OS sandbox |
| **Kiro** | OS sandbox (`lead_sandbox = "os"`) + `preToolUse` hook: `[policy]` deny / ask / allow with the approval queue (deny exits 2) | OS sandbox plus the git guard | Dedicated read-only agent (tools `read`, `grep`, `glob`) plus OS sandbox |
| **Cursor / generic PTY** | OS sandbox (`lead_sandbox = "os"`) + `env_allow` | OS sandbox plus the git guard | Not supported: set `[roles.reviewer] profile` to another harness |

What each protection means:

- **Static deny list**: destructive patterns written into the harness settings for the session. The harness enforces it.
- **Pre-execution hook with policy**: `octryx hook` asks the daemon before a matching tool runs. `deny` blocks, `ask` waits for a human (see [Command policy and approvals](#command-policy-and-approvals)), `allow` runs.
- **OS sandbox**: Octryx wraps the process with macOS Seatbelt or Linux Landlock (details below).
- **Codex sandbox**: the operating-system sandbox of Codex. The Octryx pre-execution hook also enforces `[policy]` when no unreviewed project hooks are present.
- **Git guard**: workers in managed worktrees can update only their own branch (`reference-transaction` hook driven by `OCTRYX_ALLOWED_REF`). It is a safety net, not a boundary: `env -u OCTRYX_ALLOWED_REF git …` bypasses it.

#### OS sandbox for the lead

By default, `[policy] lead_sandbox = "os"` wraps the lead with the Octryx OS sandbox (Seatbelt on macOS, Landlock on Linux). `octryx sessions`, `octryx sessions show` and the launcher overlays (`Ctrl-] l` / `Ctrl-] t`) report the active mode as `macos-seatbelt`, `linux-landlock`, `harness` or `none`.

- **Default allowed writes:** the repository/worktree root, the common and private Git directories (except `hooks/`, which only macOS can protect), temporary folders, the harness state directories, base and build caches (`.cache`, `Library/Caches`, `.npm`, `.cargo/registry`, `.cargo/git`, `.gradle/*`, `.m2/repository`, `go/pkg/mod`, `.bun/install/cache`, `.yarn/berry/cache`, `Library/pnpm/store`, `.local/share/pnpm/store`), `[agents.<name>] sandbox_writable`, and `[policy] lead_writable`.
- **Denied writes:** everything outside those roots, the harness settings in your home (so changing Claude settings from inside a lead does not stick) and, on macOS, the repository's Git `hooks/` directories. Opening a lead with the workdir or Git root at `HOME`, `/` or an ancestor of `HOME` is refused.
- **Default reads and network:** general disk reads (including `~/.ssh` and other sensitive paths) and network access are allowed for the lead; `sandbox_deny_read` and `sandbox_allow_read` do not apply to the lead.
- **`--no-sandbox`:** run `octryx <perfil> --no-sandbox`, `octryx --no-sandbox <perfil>` or `octryx spawn <perfil> --role lead --no-sandbox` to open a single lead run without the Octryx OS sandbox (prints a one-line warning to stderr). The flag is consumed by Octryx; everything after `--` is forwarded untouched to the harness. `--no-sandbox` is refused for workers. Resuming an existing run with the opposite choice fails instead of switching silently, telling you which mode the run uses and how to start a new run.
- **`lead_writable`:** list extra paths (after expanding `~`) in `[policy] lead_writable` to grant write access to the lead inside the OS sandbox. Set `lead_sandbox = "none"` in `octryx.toml` to disable the lead OS sandbox by default.
- **Codex lead:** when `codex_lead_sandbox` is `workspace-write` (default) or `read-only`, or when you pass an equivalent Codex flag, the lead stays on Codex's native sandbox (`harness`) because Seatbelt profiles do not nest. With `codex_lead_sandbox = "none"` or `danger-full-access`, Codex enters the Octryx OS sandbox.
- **Unavailable sandbox:** if the OS sandbox is missing or unsupported, starting the lead is refused unless you pass `--no-sandbox` or set `lead_sandbox = "none"`.
- **Not covered by the lead sandbox:** `.git/config` (and `.git/hooks` on Linux) stays writable; processes spawned outside the sandbox via system services (`open`, `launchctl`, Docker); and network or remote services.

#### macOS Seatbelt for workers, review and checks

On macOS, Octryx wraps every worker, oneshot reviewer and task check with `sandbox-exec`. Workers can write in their worktree and on their own branch; checks can write in the worktree and temporary folders; the reviewer can write in temporary folders and the configured harness state directories, but not in the worktree. Other worktrees and the Octryx data directory stay protected. The Worker profile allows only the literal `.git/packed-refs.lock` needed by Git 2.44; it does not allow `.git/packed-refs` or renaming a lock over that file. A worker could leave an orphan lock that blocks later ref operations until someone removes it, but this does not let the worker move refs. On Linux the same rules are enforced with Landlock (next section). On other operating systems, `worker_sandbox = "auto"` and `"os"` now refuse to start these processes; only `worker_sandbox = "none"` runs them unsandboxed.

The git directory of the repository is closed too, even when it sits under a writable root such as `/tmp`: only the worker's own branch ref, its reflog, its worktree folder, `objects/` and the lock above are reopened.

A sandboxed agy lead starts with `--mode accept-edits` unless you pass `--mode`, because agy's Auto mode forces its own sandbox, which cannot run inside this one. agy starts with `--no-server` inside the sandbox, because its shared local server would run commands outside it. macOS does not nest Seatbelt profiles, so harnesses that sandbox their own commands are adjusted inside the Octryx profile. Codex workers start with `-s danger-full-access`. agy gets `enableTerminalSandbox: false` in `--settings`; agy 1.6.1 ignores that key: workers are told to run commands in its bypass mode, still inside the Octryx profile.

Kiro uses a session agent in `.kiro/agents/octryx-<role>.json` in the worktree, in the Kiro V3 native format. Octryx removes it at session end and does not write agent or trust settings under `~/.kiro/`. On resume, Kiro reuses the agent stored in the conversation, so the file name is per role; Octryx waits for Kiro to release the previous conversation before resuming it.

#### Landlock on Linux

On Linux, Octryx starts each worker, oneshot reviewer and check through `octryx-sandbox --rules <file> -- <program>`. The launcher applies a Landlock ruleset generated from the same specification as the macOS profile, then runs the program; if the rules cannot be applied it refuses to start it (exit 70). `octryx doctor` reports whether the kernel and the launcher are ready.

- **Requirements:** Landlock ABI 2 or newer (kernel 5.19+) and `octryx-sandbox` next to `octryxd`. With `lead_sandbox = "os"`, `worker_sandbox = "auto"` or `worker_sandbox = "os"`, a missing requirement refuses the spawn (use `--no-sandbox` / `lead_sandbox = "none"` for the lead, or `worker_sandbox = "none"` for workers, review and checks).
- **How denials work:** Landlock can only allow. Each protected path is excluded by allowing its siblings instead, as they exist when the session starts. A worker cannot create new top-level entries in a folder that contains a protected path. This also applies to a `sandbox_writable` folder that contains a denied read path.
- **Git:** the worker can write the Git objects, its worktree metadata and its own branch ref. Branches are allowed per folder, so `octryx/worker-a` also allows the other `octryx/*` branches; a branch name without `/` opens all of `refs/heads`. `.git/config`, `.git/hooks`, `refs/heads/main` and `.git/packed-refs.lock` stay protected (Git prints a warning about the lock, the commit still succeeds).
- **Agent configuration in the worktree:** on macOS the profile denies workers, review and checks writing `octryx.toml`, `octryx-playbook.md`, `.mcp.json`, `.claude/{settings.json,settings.local.json,hooks,agents,commands}`, `.codex`, `.kiro/{settings,hooks,agents}`, `.gemini/settings.json` and `.agents/hooks.json`, and renaming or removing their parent folders. On Linux Landlock cannot deny a subfolder of a writable root without also blocking new files in the worktree root, so the OS does not block these writes. Instead, when a worker delivers, the daemon compares the commit with the task's base and, if it touches any of those paths, opens a request in `octryx approvals` before the checks (approve: continues, for that commit only; deny: the task returns to the worker with your note, same round). The lead cannot decide it. A worker that rewrites the file and reverts it before delivering is not caught on Linux.
- **Not covered:** the regex rules of the macOS profile, standard worker/reviewer network without a proxy, UDP and Unix sockets for checks (with `checks_network = "deny"`, Landlock blocks only TCP `bind` and `connect` and requires ABI 4 / kernel 6.7+), and reads beyond the deny-read list.

Docker Desktop's shared folders from macOS (`fakeowner`) do not work with Landlock; `scripts/linux/check.sh` copies the tree into the container for that reason.

If your agent keeps its state outside the folders Octryx knows, add that folder to `sandbox_writable`. Example: `cursor-agent` installed as another agent's binary that writes `~/.grok`.

By default, workers, the oneshot reviewer and task checks cannot read:

- `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.netrc`, `~/.config/gh`, `~/.kube`, `~/.docker/config.json`, `~/.npmrc`, `~/.git-credentials`, `~/.cargo/credentials.toml`.
- Other harnesses' credential files: `.claude/.credentials.json`, `.claude.json`, `.claude/backups`, `.codex/auth.json`, `.gemini/oauth_creds.json`, `.gemini/antigravity-cli/antigravity-oauth-token`, `.kiro/secrets.json`, `Library/Application Support/kiro-cli/data.sqlite3` (and `-wal`/`-shm`), `.local/share/kiro-cli/data.sqlite3` (and `-wal`/`-shm`), `.config/cursor/auth.json`, `.grok/auth.json`.

Workers and the oneshot reviewer can still read their own adapter's credential files and any credential file under their profile's `sandbox_writable`. Task checks deny all of them. Harness credential denials apply even when you customize `sandbox_deny_read`.

To allow reading a specific path (for example, private npm or cargo registries or `gh`), list the exact path in `sandbox_allow_read`:

```toml
[policy]
lead_sandbox = "os"           # os | none
lead_writable = []            # extra paths writable by the lead
worker_sandbox = "auto"       # auto | os | none (only "none" runs unsandboxed)
sandbox_deny_read = [
  "~/.ssh",
  "~/.aws",
  "~/.gnupg",
  "~/.netrc",
  "~/.config/gh",
  "~/.kube",
  "~/.docker/config.json",
  "~/.npmrc",
  "~/.git-credentials",
  "~/.cargo/credentials.toml",
]
sandbox_allow_read = ["~/.npmrc", "~/.cargo/credentials.toml", "~/.config/gh"]
checks_network = "allow"      # allow | deny (checks only)

[agents.custom]
sandbox_writable = ["~/.my-agent-state"]
```

`sandbox_allow_read` matches exact paths after expanding `~`, and removes them from both `sandbox_deny_read` and the harness credential denials.

By default, the Seatbelt profile does not restrict network access for workers or the oneshot reviewer, nor CPU use, general disk reads or cloud spend, and it does not cover credentials stored in the macOS Keychain. For task checks only, `checks_network = "deny"` adds `(deny network*)`, blocking all network access including loopback and Unix sockets on macOS (and TCP `bind`/`connect` on Linux with Landlock ABI 4+ / kernel 6.7+, leaving UDP and Unix sockets open). If `checks_network = "deny"` is requested and cannot be enforced (sandbox disabled, unavailable, or Linux kernel without ABI 4), the check does not run and reports why. The OS sandbox limits writes, configured sensitive reads and (when opted in) check network access; it is not a container or a multi-user boundary.

Add only the extra state folders the harness needs to `sandbox_writable`. Set `worker_sandbox = "none"` to run workers, review and checks without the Octryx OS sandbox.

#### Codex as lead

Outside role-based workflows, `octryx codex` defaults to `-s workspace-write`; the repository's git directory is a writable root, so the lead can still commit and merge. Writes outside the workspace are refused by the sandbox. Change it in `octryx.toml` (`octryx init` writes the key commented out):

```toml
[policy]
codex_lead_sandbox = "workspace-write"   # default; or "read-only" or "none"
```

- `read-only`: the lead can read but not write, so it cannot commit or merge itself.
- `none`: Octryx adds no sandbox flag, so the lead runs with whatever your own Codex configuration says. The Octryx `PreToolUse` hook still enforces `[policy]` unless project Codex hooks are present.
- Octryx enables `--dangerously-bypass-hook-trust` only when it injects its own `PreToolUse` hook and finds no project hooks. A `.codex/hooks.json` or `.codex/config.toml` containing `hooks` disables the injected policy hook for that session because Codex's bypass flag would trust every enabled hook.
- If you pass `-s`, `--sandbox`, `--full-auto` or `--dangerously-bypass-approvals-and-sandbox` yourself (`octryx codex -s read-only`), Octryx does not add its own flag and logs a warning. Your flag always wins.
- The default sandbox has no network. To allow it, pass the Codex override yourself: `octryx codex -c sandbox_workspace_write.network_access=true`.
- Octryx passes `-c mcp_servers.octryx.default_tools_approval_mode="approve"` for both lead and worker so Octryx MCP tools do not request approval on every call. This is safe because the daemon rejects human actions from inside a session. Override it by passing your own `mcp_servers.octryx.default_tools_approval_mode` key.

Inside the Codex sandbox, shell commands cannot connect to the daemon socket, so `octryx task show` and friends fail there. They exit non-zero with `the harness sandbox blocks the Octryx socket; use the Octryx MCP tools (e.g. /status, /dispatch) instead of the CLI` (the message is in Portuguese in the binary: `o sandbox do harness bloqueia o socket do Octryx; use as tools MCP do Octryx (ex.: /status, /dispatch) em vez da CLI`). Use the slash commands (`/dispatch`, `/ask`, `/status`, `/pause`, `/end`) or run the CLI from another terminal.

#### Pause with Codex

A paused agent should write `.octryx/handoff.md` and call the `handoff_done` tool. If the agent writes the file and goes back to the prompt without calling the tool (Codex often does), the daemon treats the file as the handoff, so the pause no longer waits for `grace_seconds`.

For Codex and Claude sessions, Octryx can deliver the pause instruction during an active turn. The daemon waits for the handoff file or for the session to settle idle; agents that cannot accept input while busy receive the instruction at the next idle prompt.

**Limits**

- Isolation from the OS user that started the daemon. A process with that uid that is *not* inside an agent session can still talk to the socket. Treat the machine as single-user.
- Protection against a harness that the human has already granted broad permissions.
- A sandbox of the operating system on platforms other than macOS and Linux (where `lead_sandbox = "os"`, `worker_sandbox = "auto"` and `"os"` now refuse to start instead of running unsandboxed). On macOS, Seatbelt limits writes for the lead, workers, review and checks (and all network for checks when `checks_network = "deny"`); on Linux, Landlock ABI 2+ limits writes and configured sensitive reads (and TCP `bind`/`connect` for checks on ABI 4+ / kernel 6.7+ when `checks_network = "deny"`). The standard profile permits broad reads and network access by default. See [strict profiles](#optional-strict-profile) for additional restrictions.
- For the standard lead sandbox specifically, `.git/config` stays writable, and the sandbox does not contain out-of-sandbox processes triggered via system services (`open`, `launchctl`, Docker), nor network or remote services.
- CPU or cloud-spend caps. Linux network restrictions cover TCP and leave UDP and Unix sockets outside that control.
- Windows / ConPTY.
- Automatic merge of worker branches.

Agent output that flows to another agent is untrusted input. Prompt injection is part of the threat model; the reviewer is anchored on the contract and the diff, not on the worker's narrative.

## Architecture

```mermaid
flowchart LR
    Human(["Human"]) --> Lead["Lead PTY<br/>octryx claude"]
    Lead --> Daemon["octryxd"]
    Daemon --> Bus[(Event bus)]
    Daemon --> W1["Worker PTY"]
    Daemon --> W2["Worker PTY"]
    Daemon --> Rev["Oneshot reviewer"]
    W1 --> WT1["worktree + branch"]
    W2 --> WT2["worktree + branch"]
    Lead -. MCP .-> Daemon
    W1 -. MCP .-> Daemon
```

Code lives under [`crates/`](crates/): `octryx-core`, `octryx-bus`, `octryx-pty`, `octryx-adapters`, `octryx-checks`, `octryx-confinement`, `octryx-netproxy`, `octryxd`, `octryx-cli`. See the [crate map](crates/README.md) and [architecture guide](docs/architecture.md).

## Contributing

Update the affected guides and the [unreleased changelog](CHANGELOG.md#unreleased) in the same PR as any user-facing change. Run `python3 -B -m unittest discover -s scripts/tests -p test_docs.py` to check release references and local Markdown links. See the [documentation checklist](docs/releasing.md#manutenção-da-documentação).

For compact validation output, use `scripts/check-resumido.sh local`, `linux` or `dados`. Each check keeps a private local log and returns its original exit status. CI uses synthetic data.

Run `scripts/check-sensitive.sh` after staging and **before pushing**. Use `--all` to check the entire Git index. Both modes read the exact staged bytes even when local edits differ. The scan covers common credential formats, user paths and private artifacts. Review the diff too, especially images and test fixtures. Keep plans, execution reports, transcripts, database backups and logs local. If a secret was published, revoke it immediately and follow [SECURITY.md](SECURITY.md). Removing a file from a new commit leaves earlier copies in Git history.

Useful work right now: adapters as harnesses change, deterministic tests, threat-model gaps, and Linux validation. Before opening a pull request, run `scripts/check.sh` and `scripts/check-sensitive.sh --all` (secret and personal-data scan). Tests never call real harnesses; the real-session driver and its fake-harness self-test are documented in [`scripts/real/`](scripts/real/README.md). Open an issue to start a discussion.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Octryx by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

---

<p align="center">
  <img src="assets/icon.png" alt="Octryx mascot" width="120">
</p>

<p align="center">
  Many agents, one coordination layer.<br>
  Visible terminals. A deterministic core. A human still in charge.
</p>

<p align="center">
  <strong>Octryx — Command the swarm.</strong>
</p>

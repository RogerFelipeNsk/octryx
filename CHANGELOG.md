# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.12.0] - 2027-01-01

### Fixed

- Resume the owning run when a lead is reopened with the client's conversation ID (`--conversation`, `--resume` or `resume`) instead of silently creating another run. On exit, print the `octryx continue` command and return to the shell without waiting for a key press.
- Require project readiness for lead-created tasks and verify approved dependencies against the worker checkout.
- Require operator-supplied checks for board delegation and prevent empty results from counting as evidence.
- Report invalid context budgets without a Python traceback and run Desktop Rust tests in CI.

### Added

- [Track a delivery across runs](docs/esteira/ondas/entregas.md) in the Desktop and CLI with a project-scoped ID, explicit dependencies and revision evidence.
- Version project identity in `octryx/projeto.toml` (with `octryx/` protected from worker writes) and confirm local clone links via `octryx projeto vincular [--confirmar]` (human-only outside sessions and the OS sandbox; `octryx projeto status` does not require a human terminal).
- Share daemon deliveries and local board state (drafts, cards and delegation) across confirmed clones without migrating or deleting existing data. Confirmed board links survive switching to a branch without `octryx/projeto.toml` (a directory leaves only if it declares another project ID); if `projects.json` cannot be read, a directory without its own state errors without creating a new state while one with its own state opens it with a warning. Daemon deliveries still depend on `octryx/projeto.toml`. Unconfirmed clones stay isolated with a warning; if both clones already have their own `state.v1`, each keeps seeing its own with a warning. Never-linked directories without `octryx/projeto.toml` keep the per-directory behavior.
- Report `<data_dir>` disk usage by category (`worktrees`, `sessions`, `database`, `boards`, `runs`, `sandbox`, `other`) and simulated removable space via `clean.list`, `octryx clean --dry-run` (default without `--apply`; `--dry-run` and `--apply` together are refused) and a read-only Desktop Settings section, preserving all unintegrated work.

- Report per-run token and credit totals, session coverage and the configured token budget in the delivery view.
- Protect local board drafts with the system vault on request. Expire renewable board cache entries after a configurable interval.
- Exercise daemon restart and recovery in the [two-project pilot](docs/esteira/ondas/0.12.md).

### Changed

- Redesign the Desktop delivery view: the lead is an octopus, each arm is a task and each sucker is a stage. Open a task to see live activity, the run timeline, checks and review, answer approvals, and see which project or run is waiting for you.
- Disable raw terminal logging (`pty.raw.log`) by default. Opt in only via global `[daemon] raw_pty_log = true` or `OCTRYX_RAW_PTY_LOG`; project `octryx.toml` cannot enable it. Pre-existing raw logs stay on disk.
- Update thiserror, uuid, tokio, ureq, toml_edit and the pinned installer used by the audit workflow.

## [0.11.0] - 2027-01-01

### Added

- Delivery plans with prerequisite checks, exclusive resource reservations and a clickable Desktop graph tracing worktrees through review.
- A read-only `octryx task plano` report with conflict reasons and evidence tied to the verified commit.

- Shared CLI and Desktop task intake with validation, delegation previews, a board connector protocol, Monday integration and a reference REST adapter.
- On-demand synchronization, encrypted connected caches and explicit status publication with conflict handling and reconciliation.

- Local project readiness checks in the CLI and Desktop, with an explicit preview and exclusive playbook creation for legacy repositories.
- Optional profile credentials scoped to the worktree in Keychain or Secret Service, plus a local expiry check.
- Bounded Markdown and symbol lookup, compact usage reports, budget alerts and average uncached volume per accepted task.

- Octryx Desktop for macOS and Linux, with per-project queues, agent and task details, individual pause controls, decision history, optional notifications and startup preferences.
- Shared Rust client for the CLI and Desktop. Recheck approval deadlines and pause timestamps before applying a decision, and detect conflicting configuration edits.

- Separate active teams, paused runs and history. Resume a checkpoint or confirm a batch of paused runs to end. The daemon checks the pause timestamp before ending each run.
- Use `octryx monitor` to review and confirm approvals, open agent terminals and track tasks across projects with mouse or keyboard. Add `--bell` for new alerts, or use `--once` or `--json` for a read-only snapshot.

## [0.7.0] - 2026-12-29

### Added

- Attach or resume with `octryx continue [RUN_ID]`. Use `--with PROFILE FLAGS...` to restart with a different lead or pass native options for one launch.
- Inspect run activity and task ownership with `octryx runs inspect RUN_ID`. Check runtime health with `octryx doctor runtime` and follow checkpoint progress in the terminal.
- Stage updates before stopping an idle daemon. Check paused checkpoint refs and configured adapters on the next launcher start after updating from this version.

- Renew Claude login from a live launcher or attach terminal with `Ctrl-] r` and explicit confirmation. Keep the PTY connected and the macOS sandbox unchanged.

- Wait for an in-progress checkpoint when resuming by ID. Report pause phase timings and support explicit Claude authentication with `octryx claude --renew-login --resume RUN_ID`.
- Allow the updater to request an idle shutdown from a matching daemon. Reject the request while work or competing calls are active.

- Connect to the current lead with `octryx attach --run RUN_ID`. Inspect data and binary locks with `octryx --json update --check`.
- Preserve a metadata-only silence summary and identify the review items involved in an oscillation.

### Fixed

- Wait for task assignment before accepting an early worker commit or reconciling a Kiro exit. Isolate synthetic crash notifications from the desktop.

- Keep Kiro turns active across silence. Report missing signals separately from terminal permission waits. Track bounded, metadata-only timings in session metrics.
- Preserve the execution budget during bounded terminal waits. Enforce an absolute Kiro deadline of the task epoch total limit plus 24 hours, including run pauses. Avoid relaunching a previously exited Kiro worker for interrupted work on resume. Reconcile pending commits when Kiro exits normally and flag interrupted work for human recovery.
- Require evidence of opposing review instructions before escalating for oscillation.
- Release pending approvals before waiting for clients at shutdown. Explain how to reconnect to active runs and why an idle daemon can delay an update.

## [0.6.0] - 2026-12-28

### Added

- Summarize recent permission signals with `octryx doctor permissions` and give specific recovery guidance for Claude Keychain login failures on macOS.

### Changed

- Notify the lead about new worker tool requests. Enable desktop approval notifications by default, omit command text from tool notices and wait up to 300 seconds by default.
- Give Kiro workers a session temporary directory with automatic cleanup. Validate the generated agent and resume flags against Kiro CLI 3.14.0.
- Prioritize `.git/` access failures over generic access errors in the same failed check event. Require the Git path and error on the same line.

## [0.5.0] - 2026-12-28

### Added

- Show check counts, blockers and missing history in lead summaries. Flag three consecutive empty waits for human attention.
- Transfer pending messages and commit the resumed run in one transaction. Restore the paused state if preparing the new sessions fails.

### Fixed

- Require matching task inputs, commit, scope and policy before reusing checks on review resume. Older reviews without this evidence require revalidation.
- Keep pending questions linked to their original request across resumes. Only accept handoff content from `.octryx/handoff.md`.
- Keep briefing writes and bounded handoff reads inside the worktree. Ignore linked input files and inputs larger than 32 KiB.
- Reject decreasing cumulative credit counters.

## [0.4.0] - 2026-12-26

### Added

- Verify and install published updates, with rollback to the previous binaries.
- Select a repository in a multi-project workspace and inspect effective access before saving restrictions.
- Inspect worktree ownership and automatically remove eligible integrated deliveries when a run ends.
- Import cumulative usage counters, group activity by client and function, and limit new workers by budget.
- Route tasks to authorized worker profiles and resume an unfinished task in the same worktree.

## [0.3.0] - 2026-12-26

### Added

- Opt into workflows with separate permissions for coordination, implementation, QA, review, Git operations and releases.
- Delegate by function and inspect effective permissions. Scope project paths and registered checks to the assigned function.
- Request human approval for GitHub writes and registered deployment commands. Audit workflow actions without recording command output.

### Fixed

- Allow lead sessions to start in a parent directory containing multiple repositories without creating Git metadata or selecting a child repository.

## [0.2.2] - 2026-12-26

### Added

- Enable GitHub for a single lead session with `octryx github SESSION_ID OWNER/REPO`. Use `off` in place of the repository to revoke access.
- Inspect pull requests, issues, CI results and failed steps. Watch a workflow run for a completion notice.
- Request human approval for each branch push, pull request, merge, tag or release.

### Changed

- Check staged files for sensitive content and internal artifacts. CI also checks the full index on Linux.
- Exclude internal plans, reports and experiments from the distributed source tree.

## [0.2.1] - 2026-12-25

### Added

- Inspect message traffic with `octryx sessions metrics`. Monitor local Codex usage by role and quota thresholds with `octryx consumo` (requires Python 3).
- Fetch full reviews on demand with `read_review` and resume from a compact run summary with `status(summary=true)`.

### Changed

- Send abbreviated approvals to the lead and include a summary when the latest approval closes a wave.
- Separate pending counts from message bodies and suppress redundant terminal hints after inbox delivery.

### Fixed

- Accept repeated acknowledgements for recent messages in the same session and preserve retries for unconfirmed messages.
- Recognize explicit permission requests in generic terminal clients and preserve OSC permission blocks across prompt redraws.

## [0.2.0] - 2026-12-24

### Added

- Global and project setup, per-field sources in `octryx config show` and private configuration backups.
- Opt-in strict profiles, guided sandbox diagnostics, explicit path grants and isolated build caches.
- Local HTTP and CONNECT proxy with scoped credentials and human domain approvals. Linux restricts TCP ports only.

### Fixed

- Skip automatic first deliveries with an unchanged tree when the task has a known base.
- Check worker file tool destinations against the worktree and effective temporary directory for Kiro.
- Explain possible background activity in idle notices and suggest fictional test data in sensitive scan feedback.

### Changed

- Sandboxed checks use a limited environment. Review builds that used daemon environment variables.
- Improved Kiro permission menu detection and guidance for agent tools. Setup skips client execution and login probes.

## [0.1.8] - 2026-12-24

This release includes the changes from the untagged 0.1.6 and 0.1.7 builds listed below. If you're upgrading from 0.1.5, finish or pause active runs before restarting the daemon. Check `octryx doctor --no-harness-exec` for sandbox support and review your project's policy settings.

### Added

- Set optional project defaults with `[roles.lead] profile` and `[roles.worker] profile`. Running `octryx` in a terminal asks before opening the configured lead. Workers use the run's default when the lead omits the profile.
- `octryx doctor --no-harness-exec` locates clients without running their version commands.
- Explicit arguments that lower client protections, such as `--yolo`, now trigger a warning showing the sandbox in use.

- Agents pause after three consecutive denials or twenty in one session. Set `[policy] max_consecutive_denials` and `max_session_denials` to change the limits. Zero disables the corresponding limit. A run keeps its original settings.
- `octryx approvals` shows the last five masked denials. Approving the pause resets the counters. The next command still needs its own policy decision. Denying keeps the pause in place. The agent can ask again after five minutes. Reads and Octryx tools remain available during a pause.
- A worker delivery that changes protected configuration, CI, hooks or common build files waits for human approval before checks. The request lists up to ten paths and applies to one commit. Denying returns the task to the worker with your note in the same round. The task clock pauses while the request is open.

### Security

- On macOS, Seatbelt blocks writes to protected Octryx and agent configuration by sandboxed workers, reviewers and checks. On both platforms the worker hook checks file edits and the daemon compares delivered commits with the task base. Linux Landlock still permits writes inside the worktree before submission.
- The internal `octryx-netproxy` library has offline tests for authenticated HTTP and CONNECT. This release does not route agent traffic through it or restrict agent domains.

### Fixed

- The daemon explicitly releases its lock on shutdown so a restart can proceed while a child process is starting.

## 0.1.7 — included in 0.1.8

### Added

- Destructive-command guard (`[policy] destructive_guard`, on by default): command hooks read the structure of shell commands and deny, ask or allow according to what would be deleted. It complements the patterns and the OS sandbox and replaces neither.
- Undo checkpoints (`[policy] undo_checkpoints`, on by default, frozen per run): before an allowed command that deletes or discards something inside the project (`rm -r`, `find -delete`, overwriting `mv`, `rsync --delete`, `git reset --hard`, `restore`, `clean -f`…), the daemon saves a snapshot of the worktree, untracked files included, in `refs/octryx/undo/<session>/<n>` and publishes `agents.<id>.undo_checkpoint`. It keeps 20 per session, skips a snapshot identical to the last one, never touches the index or the branch, and gives up after 5 s without blocking the command. It needs `destructive_guard`.
- `octryx undo` lists the undo checkpoints (git only, daemon not needed) and, with `<session>/<n> --apply [paths]`, restores vanished or changed files after saving the current state; it never deletes files, and refuses unsafe paths and calls from inside a session.
- Approval requests show the resolved targets (`targets`, up to 5) in `octryx approvals` and in the launcher.
- `octryx clean` lists managed worktrees with size, repository, branch, session and the reason each one is kept. `octryx clean --apply` asks for confirmation and removes only those that are finished, merged into the main branch and free of local changes. It never uses `--force`, never deletes branches and is refused from inside an agent session.
- `octryx doctor` now warns about a daemon older than the installed binary, high daemon CPU, worktrees over 10 GiB and runs paused for more than 7 days.
- `/start` gives the lead a way of working: it classifies the request (feature, fix, refactor, investigation or resume) and follows the steps for that kind. Without arguments it shows what is open and asks what to do. The lead does nothing when a session opens until you ask.
- An optional `octryx-playbook.md` next to `octryx.toml` tells the lead which profile, checks and rules your project uses. It guides the lead but grants no permission, and it is fixed when a run starts, like the policy. `octryx init` creates a commented template and never overwrites an existing one.
- `octryx policy show` and `octryx policy apply [--run <id>] [--yes]` compare the project's `octryx.toml` with the policy a run is using and apply the difference to sessions opened from then on. `apply` is refused from inside an agent session.
- The lead gets a message when a worker stays idle for 2 minutes with its task still in progress and nothing delivered.
- The reviewer receives the command, exit code, duration and end of the output of each check.
- MCP tool `update_task_base` lets the lead move a task's base after the worker merges or rebases onto newer commits, so those changes no longer count as part of the delivery. A commit that exists only in the worker's own branch is refused.
- A worker that is idle for 15 minutes after its task is approved is closed, and the lead is told. The branch and worktree stay. It is not closed while you are attached to its terminal, after recent typing, or with a message from the lead still to be delivered. Change the time with `[run] close_approved_after_minutes`; `0` turns it off.
- When Claude Code stops because of an API error, such as a usage limit, the session shows as `idle` with a warning instead of `busy`, and you and the lead are told.
- Approval requests show the whole command, with secrets masked and control or invisible characters made visible, the folder and the rule that asked. A command over 16 KiB is cut and can only be denied.
- An approval request no longer disappears when the hook stops waiting. The command is denied, the request stays open, and the agent gets your decision and note later. A late approval lets that exact action run once in the next 30 minutes, in the same session and folder. `deny` rules still win.
- The round and task clocks stop while a worker waits for your approval, for up to 24 hours. Repeating the same command does not open another request. Open requests are cancelled when the session or run ends or the daemon restarts.
- Command policy now also covers Claude Code `NotebookEdit` and third-party MCP tools in every harness. A tool input with a command field is checked as a command, and one with a path is checked as a file (as a write when the tool name says so). MCP tools that delete or move a file in the project also get an undo checkpoint. Octryx's own MCP tools are not checked.
- `octryx <profile> --help` (or `-h`) prints the launcher help and exits without starting a daemon or a run; `octryx <profile> -- --help` shows the harness help.

### Changed

- Projects that use Git filters such as Git LFS now get a worker worktree with the real file contents: the initial checkout runs with the filters inside the worker's OS sandbox (120 s limit, worktree removed and error returned on failure), `octryx clean` and resume compare filtered files with the index instead of always calling them changed, and the user's `post-checkout` hook stays disabled on `worktree add`.
- Git commands run by the daemon no longer execute filters, hooks or an fsmonitor configured in the repository.
- The default `ask_patterns` no longer include the generic `rm -r` pattern, now covered by `destructive_guard`. Existing `octryx.toml` files are unchanged, and the `rm` deny pattern stays.
- The lead now runs inside an OS sandbox by default. It can write in the project, its Git directory, temporary folders, build caches and the harness state, but not in the rest of your home or in other projects. Reads and network stay open. Use `--no-sandbox` for one run, `[policy] lead_writable` for extra folders or `lead_sandbox = "none"` to turn it off. Codex leads keep Codex's own sandbox.
- `worker_sandbox = "auto"` now refuses to start workers, the reviewer and checks when the OS sandbox is unavailable, instead of continuing unsandboxed. To go back to running without the OS sandbox, set `worker_sandbox = "none"` in `octryx.toml`.
- `[policy]`, `[notify]`, `[agents]` and `[roles]` are fixed when a run starts. If you edit them during a run, the run keeps the previous values and you and the lead are told once per change. The other sections are still read live.
- When a worker is replaced, the new one gets the full round time (`max_minutes`). The total task time does not change.
- Submitting a commit that is already being checked or reviewed answers "already received" instead of an error. Submitting the commit the worktree started from is refused and does not use a round.
- When Octryx itself cannot run the checks, it tries again once and then escalates the task as `checks_unavailable`. It no longer counts as a failed check: no round is used and the worker stays open. `octryx task resume` repeats the checks if the worker is still open and the worktree has not changed.
- `create_task` refuses a `base_ref` that does not exist in the repository, instead of failing later when the worker starts.

### Fixed

- CLIs without a dedicated adapter no longer show as waiting for permission, and miss their messages, when a program prints a `Permission denied` error. Recent Git versions print one on commits inside the Linux sandbox.
- Claude Code workers no longer stop at the "Trust this folder?" question of Claude 2.1.356.
- The default deny and ask patterns no longer block a command only because `grep`/`rg` search for, or `git commit -m` mentions, text like `git push`. Custom patterns still see the whole command.

### Security

- agy sessions in the sandbox start with `--no-server`, so commands never run in agy's shared server, outside the sandbox.
- The tool-use hook now denies the command when it cannot get a decision: daemon stopped or slow, invalid JSON, or missing session token. Before, the command went ahead. This applies to leads too: with the daemon stopped, tools covered by the hook are blocked in Octryx sessions.
- The `octryx.toml` inside a worker's worktree is no longer read. A worker could use it to change its own policy and sandbox, or the commands Octryx runs.
- Human-only actions (approve, deny, apply policy, pause or end a run, stop all) are now refused for any caller inside an OS sandbox, even if it detached itself from the session's process tree; run them from a terminal outside the sandbox.
- `docker`/`podman volume prune` asks for approval like `volume rm`, and global options with a value (`--context x`, `-H x`) no longer hide the subcommand.

## 0.1.6 — included in 0.1.8

### Added

- When a session waits for an answer in its own terminal for 10 seconds, usually a permission prompt of the harness itself, you get a notification and the lead gets a message with the `octryx attach` command. Nothing is sent if you already typed in that terminal. If a session goes silent for 2 minutes after an allowed file tool call, the notice says it may be waiting.
- Antigravity prompts for file, URL and tool access are recognized as waiting for permission.
- `[notify] on` accepts `needs_attention` and `reviewer_unavailable`, both on by default. An `octryx.toml` created by an earlier version already lists its events: add these two to `on` to get the new notifications.
- `octryx task cancel` works while a task is in review. A verdict that arrives later is discarded.

### Changed

- `octryx task resume` repeats only the review when the task was escalated by the reviewer (`invalid_verdict` or `reviewer_unavailable`), the delivery already passed its checks and the worktree has not changed. Otherwise it reopens the work as before.
- Antigravity workers inside the Octryx OS sandbox are told to run commands with `BypassSandbox: true`, because agy 1.6.1 ignores `enableTerminalSandbox: false`. They stay inside the Octryx profile.
- When an agent is denied access to its harness's own output through the shell, the message points to the file-reading tool. What is allowed has not changed.

### Fixed

- A reviewer that hits a usage limit or is temporarily unavailable no longer counts as an invalid verdict and no longer ends the worker. Octryx retries every 5 minutes for up to 6 hours, and that time does not count toward the task limits. After that the task is escalated as `reviewer_unavailable`.
- A worker that goes idle before committing no longer has its starting commit delivered as its own work. This happened when that commit existed only in a remote branch, such as a merge made on GitHub, and it used up a review round.
- When the reviewer process fails, the escalation reason includes its exit code and the message it printed.

### Security

- On macOS, text from agents shown in a notification can no longer run as AppleScript through the default `[notify]` command. Existing `octryx.toml` files are covered without changes. In a custom command, pass `{title}` and `{message}` as separate arguments, never inside a shell script.

## [0.1.5] - 2026-12-22

### Changed

- Checks, the reviewer and the resume briefing compare a worker's delivery with the exact commit its worktree started from, recorded when the task is assigned. The worker's `.octryx/task.json` shows that commit in `base_ref`. If the worker merges or rebases onto newer commits, those changes count as part of the delivery.

### Fixed

- A task without `base_ref` no longer fails its checks in repositories that have no `main` branch, and is no longer compared with an unrelated `main` where one exists.
- A relative or moving `base_ref`, such as `HEAD` or a branch the lead keeps committing to, no longer produces an empty or wrong diff in checks and review.

## [0.1.4] - 2026-12-22

### Changed

- A task with an explicit `base_ref` now starts its worktree from that commit, branch or tag. If the reference does not exist, `spawn_agent` fails before creating a branch or worktree; Octryx never runs `git fetch`. Without `base_ref`, the worktree still starts from the lead's `HEAD`.
- In Claude Code sessions, `@file` mentions are read through the `Read` tool (`CLAUDE_CODE_DISABLE_FILE_MENTIONS=1`), so they go through the same checks as any other read.

### Fixed

- Resuming a run whose lead or worker is Claude Code no longer exits immediately: Octryx stopped sending `--session-id` together with `--resume`. The same applies when you pass `--resume`/`-r` or `--continue`/`-c` to Claude yourself.
- Claude Code sessions can read their own project's memory and their own session's `tool-results` under `~/.claude`.

### Security

- The rest of `~/.claude` stays closed to Claude Code sessions: known files by static deny rules, everything else by a local read guard that resolves `..` and symlinks and blocks the call when it fails or is in doubt. All writes in `~/.claude` stay denied.

## [0.1.3] - 2026-12-22

### Added

- `model` and `effort` on `[agents.<name>]` profiles, applied to the lead, workers, resumed sessions and the reviewer for Claude Code, Codex, Antigravity and Kiro. Command-line flags still win.

### Security

- Antigravity sessions now go through `[policy]`: the pre-command hook was written in a form that `agy` silently ignores, so `deny_patterns` and `ask_patterns` did not apply to it. The fallback deny rules had the same problem.

### Fixed

- Claude Code workers no longer stop at the new "Trust this repository?" screen.
- The Antigravity reviewer no longer returns an empty answer after trying to run a terminal command.

## [0.1.2] - 2026-12-22

### Changed

- Updated dependencies, including `rusqlite` 0.44, `toml` 1.2, `nix` 0.32 and `ulid` 3.

### Fixed

- `octryx stop --all` now also stops the daemon process (including daemons from earlier versions) instead of only ending its sessions, so upgrades take effect.

## [0.1.1] - 2026-12-21

### Added

- Dependency auditing configuration (`deny.toml`), CI workflow (`.github/workflows/audit.yml` running `cargo audit` and `cargo deny check`) and weekly grouped Dependabot updates (`.github/dependabot.yml`).
- `SECURITY.md` with supported versions, private GitHub vulnerability reporting instructions and sandbox scope limits.
- `CHANGELOG.md` following Keep a Changelog.
- Build provenance attestations (`actions/attest-build-provenance`) generated for release tarballs before publishing.
- `[policy] sandbox_allow_read` (default empty) to remove exact paths (after expanding `~`) from both `sandbox_deny_read` and cross-harness credential denials, including in the `octryx init` template.
- `[policy] checks_network` (`allow` default or `deny`, including in the `octryx init` template) to restrict network access for task checks only without affecting workers or the oneshot reviewer: macOS applies `(deny network*)` (blocking all network, loopback and Unix sockets); Linux applies Landlock ABI 4+ TCP `bind`/`connect` restrictions via a backwards-compatible `deny_network` field in serialized `LandlockRules` (version remains `1`). When `deny` cannot be enforced (sandbox disabled, unavailable, or Linux without ABI 4), the check does not run and reports the missing requirement.

### Changed

- Pinned all GitHub Actions across CI, audit and release workflows to full commit SHAs.
- Updated `docs/releasing.md` to cover PR-based releases into `main`, `CHANGELOG.md` updates and `gh attestation verify`.

### Fixed

- The daemon scheduler no longer spins at high CPU when expired deliveries remain in the event bus without an active consumer.
- Ending a run now cleans up consumer state and pending inbox deliveries for all of its sessions (including sessions replaced across resumes and leftovers from ended runs after a daemon restart), while keeping paused runs and the event log intact.

### Security

- Updated `serde_json` to `1.0.157` and `rusqlite` to `0.41` (`libsqlite3-sys` `0.39.1`) to fix reported vulnerabilities, and moved `serde`/`pin-project-lite` off yanked versions. `chrono` (`RUSTSEC-2026-0543`, unmaintained notice) remains ignored with justification in `.cargo/audit.toml` and `deny.toml`.
- Expanded default sandbox read denials (`[policy] sandbox_deny_read` and `default_deny_read`) to include `~/.config/gh`, `~/.kube`, `~/.docker/config.json`, `~/.npmrc`, `~/.git-credentials` and `~/.cargo/credentials.toml`.
- Denied reading other harnesses' credential files across workers, the oneshot reviewer and task checks (even when `sandbox_deny_read` is customized), while keeping each adapter's own credentials and paths under `sandbox_writable` readable for workers and reviewers. Documented that the macOS Keychain is not covered.

## [0.1.0] - 2026-12-19

### Added

- Initial release of Octryx (`octryx`, `octryxd`, and `octryx-sandbox` on Linux).
- Local orchestration runtime with dedicated adapters for Claude Code, Codex CLI, Antigravity (`agy`) and Kiro CLI, plus a generic PTY adapter for other CLIs.
- Embedded SQLite event bus, task state machine, managed git worktrees, checks pipeline, oneshot reviewer, pause/checkpoint/resume flow and `octryx doctor`.
- Command policy (`deny` / `ask` / `allow`) with human approvals, per-session MCP authentication, caller identification on the Control API and a git reference guard on worker worktrees.
- OS sandbox for workers, review and checks using Seatbelt on macOS and Landlock (ABI 2+) on Linux.
- Prebuilt release binaries for macOS (`aarch64`, `x86_64`) and Linux (`x86_64`, `aarch64`, glibc 2.36+), installer script (`scripts/install.sh`) and CI workflows.

[Unreleased]: https://github.com/RogerFelipeNsk/octryx/compare/v0.12.0...HEAD
[0.12.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.7.0...v0.11.0
[0.7.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.2.2...v0.3.0
[0.2.2]: https://github.com/RogerFelipeNsk/octryx/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/RogerFelipeNsk/octryx/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.8...v0.2.0
[0.1.8]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.5...v0.1.8
[0.1.5]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/RogerFelipeNsk/octryx/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/RogerFelipeNsk/octryx/releases/tag/v0.1.0

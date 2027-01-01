# Security Policy

## Release scope

This document describes the [0.11.0 release](https://github.com/RogerFelipeNsk/octryx/releases/tag/v0.11.0). Check both `octryx --version` and `octryxd --version` when reporting a problem. Use `octryx status` to identify the running daemon. See [upgrade instructions](README.md#upgrade-an-existing-installation) and the [changelog](CHANGELOG.md) for fixes in later releases.

## Board data in the 0.12.0-alpha.1 preview

Connected caches require the system vault. Local drafts remain plaintext until you run `octryx board --versao N proteger`. Keep access to the original vault and data directory. Losing the key can make protected data unreadable. Expiry runs on access and covers renewable cards and pagination only. Imported drafts, queued changes and receipts persist. See the [retention guide](docs/esteira/ondas/0.12.md).

## Reporting a Vulnerability

Please report suspected vulnerabilities privately through GitHub's security advisory flow:

1. Open the repository's **Security** tab on GitHub.
2. Click **Report a vulnerability**.
3. Include the affected version, steps to reproduce, and the impact you observed.

Do not open a public issue for security vulnerabilities.

## Sandbox Scope and Limits

Octryx is a **local, same-user** orchestration runtime, not a container or multi-tenant boundary. The OS sandbox (Seatbelt on macOS, Landlock on Linux) limits what workers, the oneshot reviewer and task checks can write and protects configured sensitive paths, but it does not isolate processes from the OS user that started the daemon.

## Workflow permissions

Without a workflow, the lead can use GitHub after a human enables access for the specific session and repository. With a workflow, the configured function determines which actions an eligible session can request. Enabling GitHub does not grant all actions. Each remote write requires its own human decision.

Review the global workflow definitions, executable paths, arguments, branch rules and strict sandbox grants before activating a workflow in a project. A registered deployment command runs outside the checkout with a cleared environment. Only register programs you control. A task verdict does not authorize a deployment. See the [workflow guide](docs/workflows.md#approvals).

## Updates and recovery

The installer checks SHA-256. The built-in updater also verifies the GitHub build attestation against the release workflow and tag. For manual verification against a specific commit, follow the [release guide](docs/releasing.md). Keep the installation directory writable only by trusted users. The updater waits for the daemon to exit. Rollback restores executables and leaves application data and credentials in place.

The daemon accepts only `.octryx/handoff.md` for handoffs, including when reopening older manifests. Handoff and feedback inputs must be regular files of at most 32 KiB inside the worktree. The daemon rejects symbolic links and files with multiple hard links. The briefing includes up to 2 KiB of handoff text. Treat this text, task goals and feedback as untrusted data. Keep secrets out of these files.

Pending approvals expire on pause or crash recovery. Restore GitHub access separately for each resumed session. A resumed review requires evidence tied to the submission and its inputs. Check external operations before replaying a message whose acknowledgment was lost.

## Project boundaries

In [managed workspaces](docs/workspaces.md#project-permissions), project and task rules narrow the global grants. Credentials and network destinations require explicit grants. Keep credentials outside the workspace. Use `octryx workspace permissions` to inspect effective access before applying restrictions. Usage reports contain client-declared counters. They can limit new delegations and cannot enforce a provider billing cap.

## Limits

- No isolation from other processes running as the same OS user.
- No protection against broad permissions the user has already granted to a harness.
- With the standard worker profile, general disk reads outside the default deny list (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.netrc`, `~/.config/gh`, `~/.kube`, `~/.docker/config.json`, `~/.npmrc`, `~/.git-credentials`, `~/.cargo/credentials.toml`) and other harnesses' credential files remain readable unless added to `sandbox_deny_read`. Paths listed in `sandbox_allow_read` are explicitly reopened by exact path.
- Credentials stored in the macOS Keychain are not covered by the OS sandbox.
- The default standard profile allows worker and reviewer network access. Strict profiles and active workflows use separate domain controls. The operating system sandbox sets no CPU or spending budget.
- Workflow checks use network denial. Outside a workflow, setting `[policy] checks_network = "deny"` applies to task checks only: on macOS it blocks all network (including loopback and Unix sockets) via `(deny network*)`; on Linux it blocks TCP `bind` and `connect` via Landlock ABI 4+ (kernel 6.7+), leaving UDP and Unix sockets open. When `checks_network = "deny"` cannot be enforced (sandbox disabled, unavailable or Linux without ABI 4), the check is refused with an explicit reason instead of running unrestricted.
- On Linux, Landlock cannot express the regex rules of the macOS profile and protects paths by allowing their existing siblings at session start.
- Windows is not supported.

For the full threat model and per-harness guardrails, see [`README.md#security-model`](README.md#security-model) and [`README.md#guardrails-by-harness-and-role`](README.md#guardrails-by-harness-and-role).

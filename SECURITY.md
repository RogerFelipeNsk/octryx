# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` | Yes |
| `< 0.1.0` | No |

Security fixes are released on the latest `0.1.x` version.

## Reporting a Vulnerability

Please report suspected vulnerabilities privately through GitHub's security advisory flow:

1. Open the repository's **Security** tab on GitHub.
2. Click **Report a vulnerability**.
3. Include the affected version, steps to reproduce, and the impact you observed.

Do not open a public issue for security vulnerabilities.

## Sandbox Scope and Limits

Octryx is a **local, same-user** orchestration runtime, not a container or multi-tenant boundary. The OS sandbox (Seatbelt on macOS, Landlock on Linux) limits what workers, the oneshot reviewer and task checks can write and protects configured sensitive paths, but it does not isolate processes from the OS user that started the daemon.

Notable limits include:

- No isolation from other processes running as the same OS user.
- No protection against broad permissions the user has already granted to a harness.
- General disk reads outside the default deny list (`~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.netrc`, `~/.config/gh`, `~/.kube`, `~/.docker/config.json`, `~/.npmrc`, `~/.git-credentials`, `~/.cargo/credentials.toml`) and other harnesses' credential files remain readable unless added to `sandbox_deny_read`. Paths listed in `sandbox_allow_read` are explicitly reopened by exact path.
- Credentials stored in the macOS Keychain are not covered by the OS sandbox.
- Network access for workers and the oneshot reviewer, CPU usage and cloud spend are not restricted by the OS sandbox. Setting `[policy] checks_network = "deny"` applies to task checks only: on macOS it blocks all network (including loopback and Unix sockets) via `(deny network*)`; on Linux it blocks TCP `bind` and `connect` via Landlock ABI 4+ (kernel 6.7+), leaving UDP and Unix sockets open. When `checks_network = "deny"` cannot be enforced (sandbox disabled, unavailable or Linux without ABI 4), the check is refused with an explicit reason instead of running unrestricted.
- On Linux, Landlock cannot express the regex rules of the macOS profile and protects paths by allowing their existing siblings at session start.
- Windows is not supported.

For the full threat model and per-harness guardrails, see [`README.md#security-model`](README.md#security-model) and [`README.md#guardrails-by-harness-and-role`](README.md#guardrails-by-harness-and-role).

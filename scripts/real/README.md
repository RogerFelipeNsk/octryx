# Octryx real-session driver

`ox.py` speaks the local Control API and `session.attach` framing. It provides `rpc`, `screen`, `type`, `key`, `wait-state`, and `events`. Install `pyte` only in this directory's ignored venv:

```sh
python3 -m venv scripts/real/.venv
scripts/real/.venv/bin/pip install pyte
scripts/real/.venv/bin/python scripts/real/ox.py --help
```

Pass a short `--data-dir` when starting the daemon and to every driver command. On macOS the Unix socket path must stay below 104 bytes. `screen`, `type` and `key` attach to the session; when no terminal is attached, the attach resizes the PTY to the given `--cols`/`--rows` (default 80×24), so pass the size the session was spawned with to avoid redraws. `scripts/real/selftest.sh` exercises screen reading, typing, state waiting, and SQLite events with a fake `pty-generic` process; it does not launch a real harness.

## Safety and trust cleanup

Use a temporary repository and temporary data directory for real runs. Set `[notify] command = []` in its `octryx.toml`. After a run, check that the test directory has no trust entry in the harness configs:

```sh
scripts/real/.venv/bin/python scripts/real/ox.py trust-check /tmp/example-octryx-run
```

`trust-check` only reads `~/.codex/config.toml` and `~/.claude.json`. It reports a Codex `[projects."<dir>"]` entry or Claude `hasTrustDialogAccepted = true` for the exact directory. The run is clean only when the exit code is 0 (`matches` empty and no `inconclusive`). Exit 1 means an entry was found; exit 2 means a config could not be read, so cleanliness is unknown. On Python < 3.11 (no `tomllib`) the Codex check falls back to the exact `[projects."<dir>"]` table header. Harnesses may write state such as `[hooks.state]`, `[tui.*]`, or project records themselves, so a config-file checksum alone does not prove trust cleanup.

## Repeatable pause/resume scenario

`pause-resume.sh` runs the EXEC-010 V5 scenario with a real harness, so it refuses to start without `OCTRYX_REAL=1`:

```sh
cargo build --release
OCTRYX_REAL=1 scripts/real/pause-resume.sh 3 codex
```

Each run creates a temporary repository (via `octryx init`, with `[notify] command = []`) and its own release `octryxd`. Then `pause_resume.py`:

1. spawns a lead and accepts the trust modal (Esc on an update modal, never Enter);
2. starts a long turn and runs `octryx pause` while the lead is busy;
3. checks the instruction delivery, `.octryx/handoff.md` and the `PAUSED` run;
4. calls `run.resume`, waits for the new lead, and ends the run.

After each run, the wrapper stops the daemon and runs `trust-check` on the temporary repository. It prints one JSON line per run and keeps the temporary directory only when a run fails. The script uses the harness quota (a few short turns per run).

For manual inspection during a scenario:

```sh
ox.py --data-dir /tmp/example-octryx-data screen <session-id>
ox.py --data-dir /tmp/example-octryx-data wait-state <session-id> busy 20
ox.py --data-dir /tmp/example-octryx-data events 'runs.*.paused'
```

Never use a production checkout or allow a test notification command to run arbitrary shell commands.

## Offline proxy checks

Run `cargo test --locked --offline -p octryx-netproxy` after fetching dependencies. The tests use Rust TCP clients on loopback, a fake resolver and local servers. The CONNECT test sends a synthetic TLS record prefix and verifies the exact bytes received by the server. It does not verify any installed client or complete a TLS handshake.

Keep proxy tests independent of installed AI clients and system credential stores. A temporary HOME and network restrictions alone do not isolate the macOS Keychain. Use a disposable VM with a separate test account for checks that require a real client.

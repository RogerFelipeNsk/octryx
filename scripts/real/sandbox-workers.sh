#!/bin/sh
# REAL harnesses as sandboxed workers (EXEC-013 L1).
# Usage: OCTRYX_REAL=1 scripts/real/sandbox-workers.sh [profiles...]   (default: claude codex agy cursor)
#        OCTRYX_REAL=1 scripts/real/sandbox-workers.sh cycle            (L2: real Codex task cycle)
#        OCTRYX_CYCLE_HARNESS=kiro picks the lead, worker and reviewer harness of the cycle.
#        OCTRYX_CYCLE_MODEL / OCTRYX_CYCLE_EFFORT set `model` / `effort` on that profile.
# Temporary repo with `[notify] command = []`, its own release octryxd, sandbox_workers.py,
# daemon stop, trust-check on the repo and on each worktree. Uses the real harnesses and
# their quota, so it never runs without OCTRYX_REAL=1.
# OCTRYX_SANDBOX_EXTRA="~/.grok" adds a writable root to the cursor profile (when
# cursor-agent is another agent's binary that keeps its state elsewhere).
set -eu

[ "${OCTRYX_REAL:-}" = 1 ] || { echo "this drives real harnesses; set OCTRYX_REAL=1 to run it" >&2; exit 2; }
[ "$#" -gt 0 ] || set -- claude codex agy cursor
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
python="$root/scripts/real/.venv/bin/python"
octryx="$root/target/release/octryx"
octryxd="$root/target/release/octryxd"
test -x "$python" || { echo "create scripts/real/.venv and install pyte first" >&2; exit 2; }
test -x "$octryxd" || { echo "build first: cargo build --release" >&2; exit 2; }

tmp=$(mktemp -d /tmp/oxsw.XXXXXX)
tmp=$(CDPATH= cd -- "$tmp" && pwd -P)
data="$tmp/d"; repo="$tmp/r"
mkdir -p "$data" "$repo"
(
    cd "$repo"
    git init -q -b main
    "$octryx" init >/dev/null
    OCTRYX_SANDBOX_EXTRA="${OCTRYX_SANDBOX_EXTRA:-}" OCTRYX_CYCLE_HARNESS="${OCTRYX_CYCLE_HARNESS:-codex}" \
        OCTRYX_CYCLE_MODEL="${OCTRYX_CYCLE_MODEL:-}" OCTRYX_CYCLE_EFFORT="${OCTRYX_CYCLE_EFFORT:-}" "$python" - <<'PY'
import os, re
s = open("octryx.toml").read()
s, n = re.subn(r"(\[notify\]\s*\ncommand = )\[.*?\n\]", r"\1[]", s, count=1, flags=re.S)
assert n == 1, "could not neutralise [notify] command"
# Reviewer on the cycle harness, Codex by default (keeps Claude quota untouched).
harness = os.environ.get("OCTRYX_CYCLE_HARNESS") or "codex"
s, n = re.subn(r'(\[roles\.reviewer\]\nprofile = )"claude"', rf'\1"{harness}"', s, count=1)
assert n == 1, "could not set the reviewer profile"
for key in ("effort", "model"):
    value = os.environ.get(f"OCTRYX_CYCLE_{key.upper()}")
    if value:
        s, n = re.subn(rf"(\[agents\.{harness}\]\n)", rf'\1{key} = "{value}"\n', s, count=1)
        assert n == 1, f"could not set {key} on the {harness} profile"
extra = os.environ.get("OCTRYX_SANDBOX_EXTRA")
if extra:
    s, n = re.subn(r'sandbox_writable = \["~/\.cursor"\]', f'sandbox_writable = ["~/.cursor", "{extra}"]', s, count=1)
    assert n == 1, "could not add OCTRYX_SANDBOX_EXTRA to the cursor profile"
open("octryx.toml", "w").write(s)
PY
    grep -q '^command = \[\]' octryx.toml
    echo "# sandbox-workers" > README.md
    git add -A && git commit -qm init
)

"$octryxd" --data-dir "$data" >"$tmp/daemon.log" 2>&1 &
daemon_pid=$!
tries=0
while [ ! -S "$data/octryxd.sock" ]; do
    tries=$((tries + 1)); [ "$tries" -lt 100 ] || { cat "$tmp/daemon.log"; exit 1; }
    sleep 0.05
done

echo "== sandboxed workers ($*) in $tmp" >&2
if [ "$1" = cycle ]; then
    driver="$root/scripts/real/sandbox_cycle.py"; shift
else
    driver="$root/scripts/real/sandbox_workers.py"
fi
if "$python" "$driver" --data-dir "$data" --octryx "$octryx" \
    --repo "$repo" "$@" >"$tmp/result.jsonl"; then rc=0; else rc=$?; fi
cat "$tmp/result.jsonl"

"$octryx" stop --all --data-dir "$data" >/dev/null 2>&1 || true
kill -TERM "$daemon_pid" 2>/dev/null || true
wait "$daemon_pid" 2>/dev/null || true

trust=0
for dir in "$repo" "$data"/worktrees/*; do
    [ -d "$dir" ] || continue
    if "$python" "$root/scripts/real/ox.py" trust-check "$dir" >/dev/null; then :; else trust=1; echo "trust entry left for $dir" >&2; fi
done
echo "trust-check rc=$trust"
if [ "$rc" -eq 0 ] && [ "$trust" -eq 0 ]; then
    git -C "$repo" worktree prune 2>/dev/null || true
    rm -rf "$tmp"; echo "sandbox-workers: passed"
else
    echo "sandbox-workers: FAILED (kept $tmp)"; exit 1
fi

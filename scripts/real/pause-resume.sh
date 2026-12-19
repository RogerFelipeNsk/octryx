#!/bin/sh
# Repeatable REAL pause/resume scenario (EXEC-010 V5, EXEC-011 L2).
# Usage: OCTRYX_REAL=1 scripts/real/pause-resume.sh [runs=3] [profile=codex]
# Each run: temporary repo with `[notify] command = []`, its own release octryxd,
# pause_resume.py, daemon stop, trust-check on the temporary repo. It uses the real
# harness and its quota, so it never runs without OCTRYX_REAL=1.
set -eu

[ "${OCTRYX_REAL:-}" = 1 ] || { echo "this drives a real harness; set OCTRYX_REAL=1 to run it" >&2; exit 2; }
runs=${1:-3}
profile=${2:-codex}
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
python="$root/scripts/real/.venv/bin/python"
octryx="$root/target/release/octryx"
octryxd="$root/target/release/octryxd"
test -x "$python" || { echo "create scripts/real/.venv and install pyte first" >&2; exit 2; }
test -x "$octryxd" || { echo "build first: cargo build --release" >&2; exit 2; }

failed=0
i=1
while [ "$i" -le "$runs" ]; do
    # Short base: the Unix socket path must stay below 104 bytes on macOS.
    tmp=$(mktemp -d /tmp/oxpr.XXXXXX)
    tmp=$(CDPATH= cd -- "$tmp" && pwd -P)
    data="$tmp/d"; repo="$tmp/r"
    mkdir -p "$data" "$repo"
    (
        cd "$repo"
        git init -q -b main
        "$octryx" init >/dev/null
        "$python" - <<'PY'
import re
s = open("octryx.toml").read()
s, n = re.subn(r"(\[notify\]\s*\ncommand = )\[.*?\n\]", r"\1[]", s, count=1, flags=re.S)
assert n == 1, "could not neutralise [notify] command"
open("octryx.toml", "w").write(s)
PY
        grep -q '^command = \[\]' octryx.toml
        echo "# pause-resume" > README.md
        git add -A && git commit -qm init
    )

    "$octryxd" --data-dir "$data" >"$tmp/daemon.log" 2>&1 &
    daemon_pid=$!
    tries=0
    while [ ! -S "$data/octryxd.sock" ]; do
        tries=$((tries + 1)); [ "$tries" -lt 100 ] || { cat "$tmp/daemon.log"; exit 1; }
        sleep 0.05
    done

    echo "== run $i/$runs ($profile) in $tmp" >&2
    if "$python" "$root/scripts/real/pause_resume.py" --data-dir "$data" --octryx "$octryx" \
        --repo "$repo" --profile "$profile" >"$tmp/result.json"; then rc=0; else rc=$?; fi
    cat "$tmp/result.json"

    "$octryx" stop --all --data-dir "$data" >/dev/null 2>&1 || true
    kill -TERM "$daemon_pid" 2>/dev/null || true
    wait "$daemon_pid" 2>/dev/null || true

    if "$python" "$root/scripts/real/ox.py" trust-check "$repo" >"$tmp/trust.json"; then trust=0; else trust=$?; fi
    echo "trust-check rc=$trust" >&2
    if [ "$rc" -ne 0 ] || [ "$trust" -ne 0 ]; then
        failed=$((failed + 1))
        echo "run $i FAILED; kept $tmp for inspection" >&2
    else
        rm -rf "$tmp"
    fi
    i=$((i + 1))
done

echo "pause-resume: $((runs - failed))/$runs passed" >&2
[ "$failed" -eq 0 ]

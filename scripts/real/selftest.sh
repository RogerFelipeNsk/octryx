#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
venv="$root/scripts/real/.venv"
python="$venv/bin/python"
tmp=$(mktemp -d /tmp/ox.XXXXXX)
data="$tmp/d"
repo="$tmp/r"
daemon_pid=
cleanup() {
    if [ -n "$daemon_pid" ]; then kill -TERM "$daemon_pid" 2>/dev/null || true; wait "$daemon_pid" 2>/dev/null || true; fi
}
trap cleanup EXIT INT TERM

test -x "$python" || { echo "create scripts/real/.venv and install pyte first" >&2; exit 2; }
mkdir -p "$data" "$repo"
cat > "$repo/echo.py" <<'PY'
#!/usr/bin/env python3
import select, sys, time
print("ready> ", end="", flush=True)
deadline = time.monotonic() + 20
while time.monotonic() < deadline:
    ready, _, _ = select.select([sys.stdin], [], [], 0.2)
    if ready:
        line = sys.stdin.readline()
        if not line:
            break
        print("echo:" + line.rstrip() + "\nready> ", end="", flush=True)
PY
chmod +x "$repo/echo.py"
cat > "$repo/octryx.toml" <<EOF
[notify]
command = []

[agents.echo]
command = "$repo/echo.py"
adapter = "pty-generic"
env_allow = ["PATH"]
EOF

"$root/target/debug/octryxd" --data-dir "$data" >"$tmp/daemon.log" 2>&1 &
daemon_pid=$!
tries=0
while [ ! -S "$data/octryxd.sock" ]; do
    tries=$((tries + 1)); [ "$tries" -lt 100 ] || { cat "$tmp/daemon.log"; exit 1; }
    sleep 0.05
done

driver="$root/scripts/real/ox.py"
"$python" "$driver" --data-dir "$data" rpc session.spawn "{\"profile\":\"echo\",\"role\":\"lead\",\"workdir\":\"$repo\",\"session_id\":\"selftest-1\",\"cols\":80,\"rows\":24}" >/dev/null
"$python" "$driver" --data-dir "$data" screen selftest-1 >"$tmp/screen-before.txt"
"$python" "$driver" --data-dir "$data" type selftest-1 hello --enter
"$python" "$driver" --data-dir "$data" wait-state selftest-1 idle 8 >/dev/null
"$python" "$driver" --data-dir "$data" screen selftest-1 >"$tmp/screen-after.txt"
grep -q 'echo:hello' "$tmp/screen-after.txt"
"$python" "$driver" --data-dir "$data" events 'agents.selftest-1.*' >"$tmp/events.jsonl"
test -s "$tmp/events.jsonl"
echo "ox.py selftest passed"

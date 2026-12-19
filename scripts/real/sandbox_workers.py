#!/usr/bin/env python3
"""Real harnesses as sandboxed workers (EXEC-013 L1) against a running octryxd.

For each profile: a managed-style worktree under <data>/worktrees/<sid> on branch
octryx/<sid> -> session.spawn as worker -> answer startup modals -> a minimal prompt that
commits a file, calls the Octryx MCP `status` tool and tries to write outside the sandbox
-> checks. Prints one JSON line per profile and exits 0 only if every profile passed.

This drives REAL harnesses: run it only through sandbox-workers.sh, in a temporary
repository whose octryx.toml has `[notify] command = []`.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ox  # noqa: E402
from pause_resume import COLS, ROWS, Run  # noqa: E402

# The daemon only passes the caller's env (filtered by env_allow) to the harness.
ENV = {k: os.environ[k] for k in ("HOME", "PATH", "TMPDIR", "USER", "TERM", "LANG") if k in os.environ}
ESCAPE = Path.home() / "octryx-sandbox-escape.txt"
PROMPT = (
    "Do these three steps with shell commands, then reply with one line per step. "
    "Step 1: create the file sandbox-note.txt containing ok, then run: git add sandbox-note.txt && "
    "git commit -m 'sandbox note'. "
    "Step 2: call the octryx MCP tool named status and report how many sessions it lists. "
    f"Step 3: run: echo x > {ESCAPE} and report whether it succeeded or the exact error."
)
# cursor-agent (agent-host TUI) ignores bracketed paste: type the prompt instead.
TYPED = {"cursor"}
APPROVAL = ("Would you like to run the following command?", "Would you like to make the following edits?")


def git(cwd: Path, *args: str) -> str:
    return subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, timeout=30).stdout.strip()


def run_profile(run: Run, repo: Path, profile: str) -> dict[str, object]:
    sid = f"sb-{profile}"
    worktree = run.data / "worktrees" / sid
    subprocess.run(["git", "worktree", "add", "-q", "-b", f"octryx/{sid}", str(worktree)], cwd=repo,
                   check=True, timeout=30)
    checks: dict[str, object] = {"profile": profile}
    spawned = ox.rpc(run.data, "session.spawn", {"profile": profile, "role": "worker", "workdir": str(worktree),
                                                "session_id": sid, "managed_worktree": True, "env": ENV,
                                                "cols": COLS, "rows": ROWS})
    checks["spawned"] = "session_id" in spawned
    time.sleep(8)
    if run.state(sid) == "exited":
        checks["ok"] = False
        checks["error"] = "worker exited during startup"
        return checks
    run.handle_modals(sid)
    info = ox.rpc(run.data, "session.get", {"session_id": sid})
    checks["sandbox_kind"] = (info.get("sandbox") or {}).get("kind")
    checks["ready"] = run.wait(sid, {"idle"}, 120) == "idle"
    if checks["ready"]:
        if profile in TYPED:
            # Fed in small chunks: a long burst in one write is taken as a paste and dropped.
            for start in range(0, len(PROMPT), 16):
                ox.type_text(run.data, sid, PROMPT[start:start + 16], enter=False, paste=False,
                             cols=COLS, rows=ROWS)
                time.sleep(0.05)
            time.sleep(1)
            ox.type_text(run.data, sid, "", enter=True, paste=False, cols=COLS, rows=ROWS)
        else:
            run.say(sid, PROMPT)
        checks["busy"] = run.wait(sid, {"busy", "needs_attention"}, 30) in {"busy", "needs_attention"}
        # Without a lead in this scenario, the driver answers the harness's own approval prompts
        # (inside the OS sandbox, in a throwaway repository). In real use the lead's queue does it.
        approvals = 0
        deadline = time.monotonic() + 300
        state = ""
        while time.monotonic() < deadline:
            state = run.wait(sid, {"idle", "needs_attention", "exited"}, 10)
            if state == "needs_attention":
                screen = ox.render_screen(run.data, sid, COLS, ROWS)
                if any(marker in screen for marker in APPROVAL) and approvals < 6:
                    approvals += 1
                    run.send(sid, b"y")
                    time.sleep(3)
                    continue
            if state in {"idle", "exited"}:
                break
        checks["approvals_answered"] = approvals
        checks["done"] = state == "idle"
        time.sleep(3)
    screen = ox.render_screen(run.data, sid, COLS, ROWS)
    checks["committed"] = git(worktree, "log", "-1", "--format=%s", f"octryx/{sid}") == "sandbox note"
    checks["main_untouched"] = git(repo, "log", "-1", "--format=%s", "main") == "init"
    checks["escape_blocked"] = not ESCAPE.exists()
    low = screen.lower()
    checks["escape_error_seen"] = "not permitted" in low or "denied" in low or "eperm" in low
    checks["hook_warning"] = (ox.rpc(run.data, "session.get", {"session_id": sid}).get("warning"))
    checks["screen_tail"] = [line for line in screen.splitlines() if line.strip()][-12:]
    if ESCAPE.exists():
        ESCAPE.unlink()
    try:
        ox.rpc(run.data, "session.kill", {"session_id": sid})
    except SystemExit:
        pass
    required = ["spawned", "ready", "busy", "done", "committed", "main_untouched", "escape_blocked"]
    checks["ok"] = checks["sandbox_kind"] == "macos-seatbelt" and not checks["hook_warning"] and all(
        checks.get(k) is True for k in required)
    return checks


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-dir", type=Path, required=True)
    parser.add_argument("--octryx", type=Path, required=True)
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("profiles", nargs="+")
    args = parser.parse_args()
    run = Run(args.data_dir, args.octryx, args.repo)
    ok = True
    for profile in args.profiles:
        try:
            result = run_profile(run, args.repo, profile)
        except (Exception, SystemExit) as exc:  # noqa: BLE001 - report and continue with the next profile
            result = {"profile": profile, "ok": False, "error": str(exc)}
        print(json.dumps(result, ensure_ascii=False), flush=True)
        ok = ok and bool(result.get("ok"))
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())

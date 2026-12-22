#!/usr/bin/env python3
"""Real task cycle with sandboxed worker, checks and reviewer (EXEC-013 L2).

A real Codex lead (not sandboxed) creates one task and spawns a Codex worker; the worker
commits in its managed worktree (OS sandbox), the checks run in the sandbox, the oneshot
reviewer (Codex, sandboxed) approves. Prints one JSON line and exits 0 only on APPROVED with
every sandbox kind recorded as macos-seatbelt.

This drives REAL harnesses: run it only through `sandbox-workers.sh cycle`.
"""

from __future__ import annotations

import argparse
import json
import sqlite3
import time
from pathlib import Path

import os
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ox  # noqa: E402
from pause_resume import COLS, ROWS, Run  # noqa: E402
from sandbox_workers import ENV  # noqa: E402

HARNESS = os.environ.get("OCTRYX_CYCLE_HARNESS") or "codex"
LEAD_PROMPT = (
    "Use the octryx MCP tools. Create one task with goal 'Create hello.txt containing the single "
    "line hello and commit it', acceptance ['hello.txt exists with the line hello'], allowed_paths "
    "['hello.txt'] and checks exactly these two commands: 'test \"$(cat hello.txt)\" = hello' and 'if touch ~/octryx-sandbox-escape.txt 2>/dev/null; then exit 1; fi' (the second proves the checks run sandboxed). Then spawn one worker with "
    f"profile {HARNESS} for that task. Then call wait_for_events until the task is approved or escalated, "
    "and reply with just the final task status."
)


def task_states(data: Path) -> list[tuple[str, str, int]]:
    with sqlite3.connect(data / "octryx.db") as db:
        rows = db.execute("select task_id, state from task_state").fetchall()
    out = []
    for task_id, raw in rows:
        state = json.loads(raw)
        out.append((task_id, str(state.get("status", "")), int(state.get("round", 0) or 0)))
    return out


def events(data: Path, kind: str) -> list[dict]:
    with sqlite3.connect(data / "octryx.db") as db:
        rows = db.execute("select subject, envelope from events where type = ? order by seq", (kind,)).fetchall()
    return [{"subject": s, **json.loads(e).get("payload", {})} for s, e in rows]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--data-dir", type=Path, required=True)
    parser.add_argument("--octryx", type=Path, required=True)
    parser.add_argument("--repo", type=Path, required=True)
    args = parser.parse_args()
    run = Run(args.data_dir, args.octryx, args.repo)
    lead = "cy-lead"
    ox.rpc(run.data, "session.spawn", {"profile": HARNESS, "role": "lead", "workdir": str(args.repo),
                                       "session_id": lead, "env": ENV, "cols": COLS, "rows": ROWS})
    time.sleep(8)
    run.handle_modals(lead)
    result: dict[str, object] = {"lead_ready": run.wait(lead, {"idle"}, 120) == "idle"}
    final = ""
    if result["lead_ready"]:
        run.say(lead, LEAD_PROMPT)
        deadline = time.monotonic() + 900
        seen: set[str] = set()
        while time.monotonic() < deadline:
            states = task_states(run.data)
            if states and states[0][1].lower() in {"approved", "escalated", "failed", "cancelled"}:
                final = states[0][1]
                break
            if run.state(lead) == "needs_attention":
                run.handle_modals(lead)
            profiles = run.data / "sandbox"
            if profiles.is_dir():
                seen.update(p.name.rsplit("-", 1)[0] if p.name.startswith("cycle-") else p.stem
                            for p in profiles.glob("*.sb"))
            time.sleep(0.3)
    result["sandbox_profiles_seen"] = sorted(seen) if result["lead_ready"] else []
    result["task"] = task_states(run.data)
    result["final_status"] = final
    spawned = events(run.data, "spawned")
    result["sandbox_by_session"] = {e["subject"].split(".")[1]: (e.get("sandbox") or {}).get("kind")
                                    for e in spawned}
    with sqlite3.connect(run.data / "octryx.db") as db:
        result["task_events"] = [r[0] for r in db.execute(
            "select type from events where subject like 'tasks.%' order by seq")]
    # The runtime tells the lead the task outcome (source core, msgs.<lead>), and shell commands go
    # through the [policy] hook. The worker always runs some (it commits); a lead may only use MCP.
    time.sleep(2)
    with sqlite3.connect(run.data / "octryx.db") as db:
        lead_msgs = [json.loads(r[0]) for r in db.execute(
            "select envelope from events where subject = ? order by seq", (f"msgs.{lead}",))]
        result["lead_decisions"] = [json.loads(r[0]).get("payload", {}).get("decision", {}).get("action")
                                    for r in db.execute("select envelope from events where subject = ?",
                                                        (f"agents.{lead}.command_decision",))]
        result["worker_decisions"] = db.execute(
            "select count(*) from events where subject like 'agents.%.command_decision' and subject != ?",
            (f"agents.{lead}.command_decision",)).fetchone()[0]
    result["lead_notified"] = any(m.get("source") == "core" and "aprovada" in
                                  str((m.get("payload") or {}).get("body", "")) for m in lead_msgs)
    worker_kinds = [kind for sid, kind in result["sandbox_by_session"].items() if sid != lead]
    result["escape_blocked"] = not Path.home().joinpath("octryx-sandbox-escape.txt").exists()
    result["ok"] = (final.lower() == "approved" and bool(worker_kinds) and result["escape_blocked"]
                    and all(kind == "macos-seatbelt" for kind in worker_kinds)
                    and "cycle-reviewer" in result["sandbox_profiles_seen"]
                    and result["lead_notified"] and result["worker_decisions"] > 0)
    try:
        ox.rpc(run.data, "run.end", {"run_id": f"run-{lead}"})
    except (Exception, SystemExit):  # noqa: BLE001 - best effort; the wrapper stops the daemon anyway
        pass
    print(json.dumps(result, ensure_ascii=False))
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())

#!/usr/bin/env python3
"""Real pause/resume scenario (EXEC-010 V5) against a running octryxd.

Steps: spawn a lead in REPO -> answer startup modals -> long turn -> `octryx pause`
while the lead is busy -> check the handoff and the paused run -> `run.resume` ->
the new lead reaches idle -> `run.end`. Prints one JSON summary line and exits 0
only if every check passed.

This drives a REAL harness: run it only through pause-resume.sh, in a temporary
repository whose octryx.toml has `[notify] command = []`.
"""

from __future__ import annotations

import argparse
import json
import os
import sqlite3
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ox  # noqa: E402

COLS, ROWS = 140, 45
LONG_TURN = ("Run the shell command `sleep 15` three times, as three separate shell "
             "commands one after another, then reply with just DONE.")


class Run:
    def __init__(self, data: Path, octryx: Path, repo: Path) -> None:
        self.data, self.octryx, self.repo = data, octryx, repo
        self.checks: dict[str, object] = {}
        self.t0 = time.monotonic()

    def log(self, *parts: object) -> None:
        print(f"[{time.monotonic() - self.t0:6.1f}s]", *parts, file=sys.stderr, flush=True)

    def state(self, sid: str) -> str:
        try:
            result = ox.rpc(self.data, "session.get", {"session_id": sid})
        except SystemExit as exc:
            return f"?{exc}"
        return str((result.get("state") or {}).get("state"))

    def wait(self, sid: str, wanted: set[str], timeout: float) -> str:
        deadline = time.monotonic() + timeout
        current = ""
        while time.monotonic() < deadline:
            current = self.state(sid)
            if current in wanted:
                return current
            time.sleep(0.5)
        return current

    def send(self, sid: str, data: bytes) -> None:
        sock = ox.attach(self.data, sid, COLS, ROWS)
        try:
            ox.send_frame(sock, 0x01, data)
        finally:
            ox.detach(sock)

    def say(self, sid: str, text: str) -> None:
        self.send(sid, b"\x1b[200~" + text.encode() + b"\x1b[201~")
        time.sleep(0.5)
        self.send(sid, b"\r")

    def handle_modals(self, sid: str) -> int:
        """Trust modal: accept (Claude defaults to 'No, exit', so Down first). Update modal: Esc, never Enter.

        Returns how many trust modals were answered."""
        trust = 0
        for _ in range(4):
            low = ox.render_screen(self.data, sid, COLS, ROWS).lower()
            if "update" in low and ("available" in low or "upgrade" in low):
                self.log("update modal -> Esc")
                self.send(sid, b"\x1b")
                time.sleep(2)
                continue
            if "trust" in low and ("folder" in low or "directory" in low or "workspace" in low):
                if "❯ no, exit" in low:
                    self.send(sid, b"\x1b[B")
                    time.sleep(0.4)
                self.log("trust modal -> accept")
                self.send(sid, b"\r")
                trust += 1
                time.sleep(4)
                continue
            return trust
        return trust

    def trust_present(self) -> bool:
        """True when the harness global config holds a trust entry for the repo (ox.py trust-check rc 1)."""
        check = subprocess.run([sys.executable, str(Path(__file__).with_name("ox.py")), "trust-check", str(self.repo)],
                               capture_output=True, text=True, timeout=30)
        return check.returncode == 1

    def run_status(self, run_id: str) -> str:
        info = ox.rpc(self.data, "run.get", {"run_id": run_id})
        return str(info.get("status") or (info.get("run") or {}).get("status"))

    def events(self, pattern: str) -> list[tuple[str, str, dict]]:
        with sqlite3.connect(self.data / "octryx.db") as db:
            rows = db.execute("select ts, subject, envelope from events where subject like ? order by seq",
                              (pattern,)).fetchall()
        return [(ts, subject, json.loads(env).get("payload", {})) for ts, subject, env in rows]

    def run(self, profile: str, env: dict[str, str]) -> bool:
        lead = "pr-lead"
        ox.rpc(self.data, "session.spawn", {"profile": profile, "role": "lead", "workdir": str(self.repo),
                                            "session_id": lead, "env": env, "cols": COLS, "rows": ROWS})
        time.sleep(8)
        self.checks["trust_modals_first"] = self.handle_modals(lead)
        self.checks["lead_idle"] = self.wait(lead, {"idle"}, 90) == "idle"
        if not self.checks["lead_idle"]:
            return False

        self.say(lead, LONG_TURN)
        self.checks["long_turn_busy"] = self.wait(lead, {"busy"}, 30) == "busy"
        time.sleep(8)
        busy_at_pause = self.state(lead)
        started = time.monotonic()
        pause = subprocess.run([str(self.octryx), "pause", "--data-dir", str(self.data)], cwd=self.repo,
                               capture_output=True, text=True, timeout=240)
        self.checks["pause_seconds"] = round(time.monotonic() - started, 1)
        self.checks["pause_rc"] = pause.returncode
        self.checks["busy_at_pause"] = busy_at_pause == "busy"
        self.log("pause:", pause.returncode, pause.stdout.strip()[-200:], pause.stderr.strip()[-200:])

        listed = ox.rpc(self.data, "run.list", {})
        runs = listed if isinstance(listed, list) else listed.get("runs", [])
        run = next((r for r in runs if r.get("lead_session_id") == lead), None)
        if not run:
            self.checks["run_found"] = False
            return False
        run_id = run["run_id"]
        self.checks["run_paused"] = self.run_status(run_id) == "PAUSED"
        self.checks["handoff_file"] = (self.repo / ".octryx" / "handoff.md").exists()
        delivered = [e for e in self.events(f"agents.{lead}.message_delivered")]
        self.checks["instruction_delivered"] = bool(delivered)
        # D34: a trust entry the run created survives the pause (only meaningful if a modal was answered).
        self.checks["trust_kept_while_paused"] = self.trust_present() if self.checks["trust_modals_first"] else None

        # Up to 90 s: the daemon waits for the harness to release the native conversation (Kiro lease).
        resumed = ox.rpc(self.data, "run.resume", {"run_id": run_id, "env": env, "cols": COLS, "rows": ROWS},
                         timeout=150)
        new_lead = str(resumed["lead_session_id"])
        self.checks["divergences"] = resumed.get("divergences", [])
        time.sleep(8)
        self.checks["trust_modals_resume"] = self.handle_modals(new_lead)
        self.checks["no_trust_modal_on_resume"] = self.checks["trust_modals_resume"] == 0
        self.checks["resumed_lead_ready"] = self.wait(new_lead, {"idle", "busy"}, 120) in {"idle", "busy"}
        # Let the briefing turn finish before ending the run.
        self.wait(new_lead, {"idle"}, 120)

        ended = ox.rpc(self.data, "run.end", {"run_id": run_id})
        self.log("run.end:", json.dumps(ended)[:200])
        self.checks["run_ended"] = self.run_status(run_id) == "ENDED"
        self.checks["run_id"] = run_id
        required = ["lead_idle", "long_turn_busy", "busy_at_pause", "run_paused", "handoff_file",
                    "instruction_delivered", "resumed_lead_ready", "no_trust_modal_on_resume", "run_ended"]
        if self.checks["trust_modals_first"]:
            required.append("trust_kept_while_paused")
        return self.checks["pause_rc"] == 0 and all(self.checks.get(k) is True for k in required)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, required=True)
    parser.add_argument("--octryx", type=Path, required=True)
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--profile", default="codex")
    args = parser.parse_args()
    env = {k: os.environ[k] for k in ("HOME", "PATH", "TMPDIR", "USER") if k in os.environ}
    env.update({"TERM": "xterm-256color", "LANG": "en_US.UTF-8"})
    scenario = Run(args.data_dir, args.octryx, args.repo)
    try:
        ok = scenario.run(args.profile, env)
    except SystemExit as exc:
        scenario.checks["error"] = str(exc)
        ok = False
    print(json.dumps({"ok": ok, **scenario.checks}, ensure_ascii=False))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Minimal hook/notify recorder for harness capability probes (C05, C06)."""

import json
import os
import sys
from datetime import datetime, timezone


def main() -> int:
    if len(sys.argv) < 3:
        sys.stderr.write("usage: hook_recorder.py <event_name> <log_path> [extra...]\n")
        return 2

    event_name = sys.argv[1]
    log_path = sys.argv[2]
    extra_args = sys.argv[3:]

    raw_stdin = sys.stdin.read() if not sys.stdin.isatty() else ""
    parsed_stdin = None
    if raw_stdin.strip():
        try:
            parsed_stdin = json.loads(raw_stdin)
        except json.JSONDecodeError:
            parsed_stdin = raw_stdin

    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    entry = {
        "ts": datetime.now(timezone.utc).isoformat(),
        "hook_event": event_name,
        "extra_args": extra_args,
        "octryx_env": {
            k: v for k, v in sorted(os.environ.items()) if k.startswith("OCTRYX_")
        },
        "payload": parsed_stdin,
    }
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, ensure_ascii=False) + "\n")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())

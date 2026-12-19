#!/usr/bin/env python3
"""Harness falso para testes da CLI Octryx (EXEC-004 TASK-B1).

Desenha um prompt, responde a uma linha com OSC 7501 working → idle,
mostra um pedido de permissão em `perm` e encerra em `exit`.
"""

from __future__ import annotations

import sys

BEL = "\x07"
OSC = "\x1b]7501;"


def emit_osc(payload: str) -> None:
    sys.stdout.write(f"{OSC}{payload}{BEL}")
    sys.stdout.flush()


def draw_prompt() -> None:
    sys.stdout.write("fake> ")
    sys.stdout.flush()


def main() -> int:
    draw_prompt()
    for raw in sys.stdin:
        line = raw.rstrip("\r\n")
        if line == "exit":
            sys.stdout.write("bye\n")
            sys.stdout.flush()
            return 0
        if line == "perm":
            emit_osc("state=blocked:kind=permission")
            sys.stdout.write("Allow? [y/n]\n")
            sys.stdout.flush()
            draw_prompt()
            continue
        emit_osc("state=working")
        sys.stdout.write(f"working: {line}\n")
        sys.stdout.flush()
        emit_osc("state=idle")
        draw_prompt()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

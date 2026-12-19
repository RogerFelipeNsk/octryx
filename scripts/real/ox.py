#!/usr/bin/env python3
"""Small driver for Octryx's local Control API and PTY attach protocol."""

from __future__ import annotations

import argparse
import json
import os
import socket
import sqlite3
import struct
import sys
import time
from pathlib import Path


def socket_path(data_dir: Path) -> Path:
    path = data_dir / "octryxd.sock"
    if len(os.fsencode(path)) >= 104:
        raise SystemExit(f"socket path exceeds the macOS limit: {path}")
    return path


def rpc(data_dir: Path, method: str, params: dict, timeout: float = 30) -> dict:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(timeout)
        sock.connect(str(socket_path(data_dir)))
        request = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
        sock.sendall((json.dumps(request) + "\n").encode())
        stream = sock.makefile("rb")
        response = json.loads(stream.readline())
        if "error" in response:
            raise SystemExit(f"RPC {method}: {response['error']}")
        return response.get("result", {})


def read_frame(sock: socket.socket) -> tuple[int, bytes]:
    header = read_exact(sock, 5)
    kind, size = header[0], struct.unpack(">I", header[1:])[0]
    return kind, read_exact(sock, size)


def read_exact(sock: socket.socket, size: int) -> bytes:
    chunks = bytearray()
    while len(chunks) < size:
        part = sock.recv(size - len(chunks))
        if not part:
            raise EOFError("attach disconnected")
        chunks.extend(part)
    return bytes(chunks)


def attach(data_dir: Path, sid: str, cols: int, rows: int) -> socket.socket:
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(5)
    sock.connect(str(socket_path(data_dir)))
    request = {"jsonrpc": "2.0", "id": 1, "method": "session.attach",
               "params": {"session_id": sid, "cols": cols, "rows": rows}}
    sock.sendall((json.dumps(request) + "\n").encode())
    response_bytes = bytearray()
    while not response_bytes.endswith(b"\n"):
        response_bytes.extend(sock.recv(1))
    response = json.loads(response_bytes)
    if "error" in response:
        sock.close()
        raise SystemExit(f"RPC session.attach: {response['error']}")
    return sock


def send_frame(sock: socket.socket, kind: int, payload: bytes = b"") -> None:
    sock.sendall(bytes([kind]) + struct.pack(">I", len(payload)) + payload)


def detach(sock: socket.socket) -> None:
    try:
        send_frame(sock, 0x04)
    finally:
        sock.close()


def render_screen(data_dir: Path, sid: str, cols: int, rows: int) -> str:
    try:
        import pyte
    except ImportError as exc:
        raise SystemExit("pyte is required for screen; install it in scripts/real/.venv") from exc
    screen = pyte.Screen(cols, rows)
    stream = pyte.Stream(screen)
    sock = attach(data_dir, sid, cols, rows)
    try:
        sock.settimeout(0.8)
        while True:
            try:
                kind, payload = read_frame(sock)
            except TimeoutError:
                break
            if kind == 0x01:
                stream.feed(payload.decode("utf-8", errors="replace"))
            elif kind == 0x05:
                break
    finally:
        detach(sock)
    return "\n".join(screen.display)


def type_text(data_dir: Path, sid: str, text: str, enter: bool, paste: bool,
              cols: int = 80, rows: int = 24) -> None:
    if paste:
        text = "\x1b[200~" + text + "\x1b[201~"
    if enter:
        text += "\r"
    # With no focused client, attach resizes the PTY to this size: pass the session's own size.
    sock = attach(data_dir, sid, cols, rows)
    try:
        send_frame(sock, 0x01, text.encode())
    finally:
        detach(sock)


KEYS = {"enter": "\r", "return": "\r", "tab": "\t", "esc": "\x1b",
        "escape": "\x1b", "backspace": "\x7f", "ctrl-c": "\x03", "ctrl-d": "\x04",
        "up": "\x1b[A", "down": "\x1b[B", "right": "\x1b[C", "left": "\x1b[D"}


def wait_state(data_dir: Path, sid: str, expected: str, timeout: float) -> dict:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        result = rpc(data_dir, "session.get", {"session_id": sid})
        state = result.get("state")
        if expected.lower() in json.dumps(state, ensure_ascii=False).lower():
            print(json.dumps(result, ensure_ascii=False, indent=2))
            return result
        time.sleep(0.1)
    raise SystemExit(f"timed out waiting for session {sid} state {expected}")


def events(data_dir: Path, pattern: str) -> None:
    db = data_dir / "octryx.db"
    like = pattern.replace("*", "%").replace(">", "%")
    with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as conn:
        rows = conn.execute(
            "SELECT seq, envelope FROM events WHERE subject LIKE ? ORDER BY seq", (like,)
        )
        for seq, envelope in rows:
            print(json.dumps({"seq": seq, "event": json.loads(envelope)}, ensure_ascii=False))


def trust_check(directory: Path) -> int:
    target = str(directory.expanduser().resolve())
    matches: list[dict] = []
    codex_path = Path.home() / ".codex" / "config.toml"
    claude_path = Path.home() / ".claude.json"
    inconclusive: list[str] = []
    if codex_path.exists():
        try:
            text = codex_path.read_text()
            try:
                import tomllib
            except ImportError:
                # Python < 3.11: no TOML parser in the stdlib. Fall back to the exact table header.
                header = f'[projects."{target}"]'
                if any(line.strip() == header for line in text.splitlines()):
                    matches.append({"file": str(codex_path), "project": target, "entry_keys": []})
            else:
                projects = tomllib.loads(text).get("projects", {})
                if target in projects:
                    matches.append({"file": str(codex_path), "project": target,
                                    "entry_keys": sorted(projects[target]) if isinstance(projects[target], dict) else []})
        except (OSError, ValueError) as exc:
            inconclusive.append(f"Codex config: {exc}")
    if claude_path.exists():
        try:
            projects = json.loads(claude_path.read_text()).get("projects", {})
            entry = projects.get(target)
            if isinstance(entry, dict) and entry.get("hasTrustDialogAccepted") is True:
                matches.append({"file": str(claude_path), "project": target,
                                "hasTrustDialogAccepted": True})
        except (OSError, ValueError) as exc:
            inconclusive.append(f"Claude config: {exc}")
    report = {"directory": target, "matches": matches}
    if inconclusive:
        # Never report a clean result when a config could not be read.
        report["inconclusive"] = inconclusive
    print(json.dumps(report, ensure_ascii=False, indent=2))
    if matches:
        return 1
    return 2 if inconclusive else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data-dir", type=Path, default=Path.home() / ".octryx")
    sub = parser.add_subparsers(dest="command", required=True)
    call = sub.add_parser("rpc"); call.add_argument("method"); call.add_argument("params", nargs="?", default="{}")
    screen = sub.add_parser("screen"); screen.add_argument("sid"); screen.add_argument("--cols", type=int, default=80); screen.add_argument("--rows", type=int, default=24)
    typing = sub.add_parser("type"); typing.add_argument("sid"); typing.add_argument("text"); typing.add_argument("--enter", action="store_true"); typing.add_argument("--paste", action="store_true"); typing.add_argument("--cols", type=int, default=80); typing.add_argument("--rows", type=int, default=24)
    key = sub.add_parser("key"); key.add_argument("sid"); key.add_argument("key"); key.add_argument("--cols", type=int, default=80); key.add_argument("--rows", type=int, default=24)
    wait = sub.add_parser("wait-state"); wait.add_argument("sid"); wait.add_argument("state"); wait.add_argument("timeout", type=float)
    event = sub.add_parser("events"); event.add_argument("subject_like")
    trust = sub.add_parser("trust-check"); trust.add_argument("directory", type=Path)
    args = parser.parse_args()
    data_dir = args.data_dir.expanduser()
    if args.command == "rpc":
        print(json.dumps(rpc(data_dir, args.method, json.loads(args.params)), ensure_ascii=False, indent=2))
    elif args.command == "screen":
        print(render_screen(data_dir, args.sid, args.cols, args.rows))
    elif args.command == "type":
        type_text(data_dir, args.sid, args.text, args.enter, args.paste, args.cols, args.rows)
    elif args.command == "key":
        key_bytes = KEYS.get(args.key.lower())
        if key_bytes is None:
            raise SystemExit(f"unknown key {args.key}; supported: {', '.join(KEYS)}")
        type_text(data_dir, args.sid, key_bytes, False, False, args.cols, args.rows)
    elif args.command == "wait-state":
        wait_state(data_dir, args.sid, args.state, args.timeout)
    elif args.command == "events":
        events(data_dir, args.subject_like)
    elif args.command == "trust-check":
        return trust_check(args.directory)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

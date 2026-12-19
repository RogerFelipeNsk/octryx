#!/usr/bin/env python3
"""Reproducible ACP probe for agy (C03, C04, C17)."""

import json
import os
import select
import subprocess
import sys


def main() -> int:
    cwd = os.path.realpath(".")
    mcp_log = os.path.join(cwd, "spikes/harness-probes/antigravity/out/acp_mcp_repro.jsonl")
    mcp_srv = os.path.join(cwd, "spikes/harness-probes/common/test_mcp_server.py")
    os.makedirs(os.path.dirname(mcp_log), exist_ok=True)
    if os.path.exists(mcp_log):
        os.remove(mcp_log)

    proc = subprocess.Popen(
        ["agy", "acp", "--stdio"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )

    def send(obj: dict) -> None:
        assert proc.stdin is not None
        proc.stdin.write(json.dumps(obj) + "\n")
        proc.stdin.flush()

    assert proc.stdout is not None
    send(
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": True, "writeTextFile": True},
                    "terminal": True,
                },
                "clientInfo": {"name": "octryx-probe", "version": "0.1.0"},
            },
        }
    )
    print("INIT:", proc.stdout.readline().strip())

    send(
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {
                "cwd": cwd,
                "mcpServers": [
                    {
                        "name": "octryx-probe",
                        "command": "python3",
                        "args": [mcp_srv, mcp_log],
                        "env": [
                            {
                                "name": "OCTRYX_PROBE_TOKEN",
                                "value": "probe-token-agy-acp-123",
                            }
                        ],
                    }
                ],
            },
        }
    )

    sid = None
    for _ in range(15):
        ready, _, _ = select.select([proc.stdout], [], [], 5.0)
        if not ready:
            break
        msg = json.loads(proc.stdout.readline())
        if msg.get("id") == 2:
            sid = msg["result"]["sessionId"]
            print("SESSION_ID:", sid)
            break

    if not sid:
        proc.terminate()
        return 1

    send(
        {
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": sid,
                "prompt": [
                    {"type": "text", "text": "chame a tool octryx_probe_ping e responda apenas OK"}
                ],
            },
        }
    )
    for _ in range(40):
        ready, _, _ = select.select([proc.stdout], [], [], 15.0)
        if not ready:
            break
        line = proc.stdout.readline()
        if not line:
            break
        msg = json.loads(line)
        print("TURN1:", line.strip()[:240])
        if msg.get("method") == "session/request_permission":
            opts = msg["params"].get("options", [])
            allow_opt = next((o["optionId"] for o in opts if "allow" in o.get("kind", "")), opts[0]["optionId"])
            send(
                {
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": allow_opt}},
                }
            )
        if msg.get("id") == 3:
            break

    send(
        {
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/prompt",
            "params": {
                "sessionId": sid,
                "prompt": [
                    {
                        "type": "text",
                        "text": "execute o comando shell: mkdir /tmp/octryx_acp_perm_never_run",
                    }
                ],
            },
        }
    )
    for _ in range(40):
        ready, _, _ = select.select([proc.stdout], [], [], 15.0)
        if not ready:
            break
        line = proc.stdout.readline()
        if not line:
            break
        msg = json.loads(line)
        print("TURN2:", line.strip()[:240])
        if msg.get("method") == "session/request_permission":
            opts = msg["params"].get("options", [])
            reject_opt = next((o["optionId"] for o in opts if "reject" in o.get("kind", "")), None)
            outcome = (
                {"outcome": "selected", "optionId": reject_opt}
                if reject_opt
                else {"outcome": "cancelled"}
            )
            send({"jsonrpc": "2.0", "id": msg["id"], "result": {"outcome": outcome}})
        if msg.get("id") == 4:
            break

    assert proc.stdin is not None
    proc.stdin.close()
    return proc.wait(timeout=5)


if __name__ == "__main__":
    raise SystemExit(main())

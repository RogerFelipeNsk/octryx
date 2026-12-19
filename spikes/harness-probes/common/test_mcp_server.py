#!/usr/bin/env python3
"""Minimal stdio MCP server for harness capability probes (C04, C17)."""

import json
import os
import sys
from datetime import datetime, timezone


def log_event(log_path: str, kind: str, data: dict) -> None:
    if not log_path:
        return
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    entry = {
        "ts": datetime.now(timezone.utc).isoformat(),
        "kind": kind,
        "data": data,
    }
    with open(log_path, "a", encoding="utf-8") as fh:
        fh.write(json.dumps(entry, ensure_ascii=False) + "\n")


def send_message(msg: dict) -> None:
    raw = json.dumps(msg, ensure_ascii=False)
    sys.stdout.write(raw + "\n")
    sys.stdout.flush()


def main() -> int:
    log_path = os.environ.get("OCTRYX_MCP_LOG", "")
    if len(sys.argv) > 1:
        log_path = sys.argv[1]

    octryx_env = {
        k: v
        for k, v in sorted(os.environ.items())
        if k.startswith("OCTRYX_") or k in ("PATH", "TERM", "PWD")
    }
    log_event(
        log_path,
        "startup",
        {
            "pid": os.getpid(),
            "argv": sys.argv,
            "env_keys_count": len(os.environ),
            "selected_env": octryx_env,
        },
    )

    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError as exc:
            log_event(log_path, "invalid_json", {"raw": line, "error": str(exc)})
            continue

        log_event(log_path, "rpc_in", req)
        method = req.get("method")
        req_id = req.get("id")

        if method == "initialize":
            params = req.get("params") or {}
            proto = params.get("protocolVersion", "2024-11-05")
            send_message(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "octryx-probe-mcp", "version": "0.1.0"},
                    },
                }
            )
        elif method == "notifications/initialized":
            continue
        elif method == "ping":
            if req_id is not None:
                send_message({"jsonrpc": "2.0", "id": req_id, "result": {}})
        elif method == "tools/list":
            send_message(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "tools": [
                            {
                                "name": "octryx_probe_ping",
                                "description": "Returns pong and confirms OCTRYX_PROBE_TOKEN inheritance.",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {
                                        "note": {"type": "string"}
                                    },
                                },
                            }
                        ]
                    },
                }
            )
        elif method == "tools/call":
            params = req.get("params") or {}
            name = params.get("name")
            if name == "octryx_probe_ping":
                token_present = "OCTRYX_PROBE_TOKEN" in os.environ
                token_val = os.environ.get("OCTRYX_PROBE_TOKEN", "")
                send_message(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [
                                {
                                    "type": "text",
                                    "text": json.dumps(
                                        {
                                            "pong": True,
                                            "token_present": token_present,
                                            "token_value": token_val,
                                        }
                                    ),
                                }
                            ]
                        },
                    }
                )
            else:
                send_message(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {"code": -32601, "message": f"Unknown tool: {name}"},
                    }
                )
        elif req_id is not None:
            send_message({"jsonrpc": "2.0", "id": req_id, "result": {}})

    return 0


if __name__ == "__main__":
    raise SystemExit(main())

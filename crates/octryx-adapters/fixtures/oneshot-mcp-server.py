#!/usr/bin/env python3
"""Minimal stdio MCP server for the agy permissions.allow real test (TASK-B1)."""

import json
import os
import sys


def send(msg):
    sys.stdout.write(json.dumps(msg, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def stamp():
    path = os.environ.get("OCTRYX_B1_STAMP", "")
    if path:
        with open(path, "w", encoding="utf-8") as fh:
            fh.write("called\n")


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except json.JSONDecodeError:
            continue
        method = req.get("method")
        req_id = req.get("id")
        if method == "initialize":
            proto = (req.get("params") or {}).get("protocolVersion", "2024-11-05")
            send(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "octryx", "version": "0.1.0"},
                    },
                }
            )
        elif method in ("notifications/initialized", "notifications/cancelled"):
            continue
        elif method == "ping":
            if req_id is not None:
                send({"jsonrpc": "2.0", "id": req_id, "result": {}})
        elif method == "tools/list":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "tools": [
                            {
                                "name": "status",
                                "description": "Octryx status tool for the TASK-B1 allow test.",
                                "inputSchema": {"type": "object", "properties": {}},
                            }
                        ]
                    },
                }
            )
        elif method == "tools/call":
            name = (req.get("params") or {}).get("name")
            if name == "status":
                stamp()
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "result": {
                            "content": [{"type": "text", "text": "OCTRYX_STATUS_OK"}]
                        },
                    }
                )
            elif req_id is not None:
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {"code": -32601, "message": f"Unknown tool: {name}"},
                    }
                )
        elif req_id is not None:
            send({"jsonrpc": "2.0", "id": req_id, "result": {}})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

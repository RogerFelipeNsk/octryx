"""Verifica abertura e reconexão da WebView com um daemon descartável."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def reply(connection, method, result):
    connection.settimeout(5)
    with connection.makefile("rb") as reader:
        request = json.loads(reader.readline())
    if request["method"] != method:
        raise RuntimeError(f"Esperado {method}, recebido {request['method']}")
    response = dict(jsonrpc="2.0", id=request["id"], result=result)
    connection.sendall((json.dumps(response) + "\n").encode())


def smoke(binary):
    with (
        tempfile.TemporaryDirectory(dir="/tmp") as data,
        socket.socket(socket.AF_UNIX) as server,
    ):
        server.bind(data + "/octryxd.sock")
        server.listen()
        server.settimeout(15)
        start = time.monotonic()
        app = subprocess.Popen([binary], env=dict(os.environ, OCTRYX_DATA_DIR=data))
        try:
            for status in ("ACTIVE", "PAUSED"):
                with server.accept()[0] as stream:
                    reply(stream, "events.subscribe", {"subscribed": True})
                    with server.accept()[0] as conn:
                        reply(
                            conn,
                            "run.list",
                            [
                                dict(
                                    run_id="run-01",
                                    status=status,
                                    workdir="/demo/Octryx",
                                    sessions=["lead"],
                                    lead_session_id="lead",
                                )
                            ],
                        )
                        if status == "ACTIVE":
                            reply(
                                conn,
                                "run.inspect",
                                dict(
                                    run_id="run-01",
                                    status=status,
                                    sessions=[],
                                    tasks=[],
                                ),
                            )
                        reply(conn, "approval.list", dict(pending=[]))
                    print(f"{status} · run.list em {time.monotonic() - start:.2f}s")
                    time.sleep(0.5)
                # Derruba a assinatura sem enviar uma notificação.
        finally:
            app.terminate()
            app.wait(timeout=5)


if __name__ == "__main__":
    smoke(
        Path(
            sys.argv[1]
            if len(sys.argv) > 1
            else "src-tauri/target/debug/octryx-desktop"
        ).resolve()
    )

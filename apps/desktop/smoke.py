"""Verifica abertura e reconexão da WebView com um daemon descartável."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


def receive(connection):
    connection.settimeout(5)
    with connection.makefile("rb") as reader:
        return json.loads(reader.readline())


def reply(connection, method, result, request=None):
    request = request or receive(connection)
    if request["method"] != method:
        raise RuntimeError(f"Esperado {method}, recebido {request['method']}")
    response = dict(jsonrpc="2.0", id=request["id"], result=result)
    connection.sendall((json.dumps(response) + "\n").encode())


def accept(server, method, runs):
    """Entrega a próxima conexão com o método esperado.

    A Esteira abre o app e consulta o plano e a pasta em conexões próprias.
    """
    while True:
        connection = server.accept()[0]
        request = receive(connection)
        if request["method"] == method:
            return connection, request
        with connection:
            run = request["params"].get("run_id")
            extra = {
                "run.delivery": dict(
                    run=run, delivery_id=None, status="ACTIVE", nodes=[]
                ),
                "run.list": runs,
            }
            if request["method"] not in extra:
                raise RuntimeError(f"Esperado {method}, recebido {request['method']}")
            reply(connection, request["method"], extra[request["method"]], request)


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
                runs = [
                    dict(
                        run_id="run-01",
                        status=status,
                        workdir="/demo/Octryx",
                        sessions=["lead"],
                        lead_session_id="lead",
                    )
                ]
                stream, request = accept(server, "events.subscribe", runs)
                with stream:
                    reply(stream, "events.subscribe", {"subscribed": True}, request)
                    conn, request = accept(server, "run.list", runs)
                    with conn:
                        reply(conn, "run.list", runs, request)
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

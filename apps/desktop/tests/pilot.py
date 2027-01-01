"""Ensaio local da 0.12 com daemon real e cliente de IA simulado em clones descartáveis."""

import concurrent.futures
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[3]
BIN = Path(os.environ.get("OCTRYX_PILOT_BIN", ROOT / "target/debug")).resolve()


def wait_for(probe, seconds=20):
    limit = time.monotonic() + seconds
    while time.monotonic() < limit:
        result = probe()
        if result:
            return result
        time.sleep(0.1)
    raise TimeoutError("tempo esgotado no piloto")


def rpc(data, method, **params):
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(40)
        conn.connect(str(data / "octryxd.sock"))
        conn.sendall(
            (
                json.dumps(dict(jsonrpc="2.0", id=1, method=method, params=params))
                + "\n"
            ).encode()
        )
        response = json.loads(conn.makefile("rb").readline())
        if "error" in response:
            raise RuntimeError(
                method, response["error"]["code"], response["error"]["message"][:150]
            )
        return response["result"]


def proxy(server, data, observed):
    # Verificar os métodos da janela sem registrar credenciais ou comandos.
    def forward(source, destination, inspect):
        try:
            with source.makefile("rb") as stream:
                for line in stream:
                    if inspect:
                        observed.append(json.loads(line)["method"])
                    destination.sendall(line)
        except (ConnectionError, OSError):
            pass
        finally:
            try:
                destination.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    while True:
        try:
            conn, _ = server.accept()
            upstream = socket.socket(socket.AF_UNIX)
            upstream.connect(str(data / "octryxd.sock"))
        except OSError:
            return
        for pair in [(conn, upstream, True), (upstream, conn, False)]:
            threading.Thread(target=forward, args=pair, daemon=True).start()


def pilot(app, repositories):
    with (
        tempfile.TemporaryDirectory(dir="/tmp") as td,
        socket.socket(socket.AF_UNIX) as server,
    ):
        root = Path(td).resolve()
        data = root / "data"
        env = dict(
            HOME=str(root),
            PATH=str(BIN) + os.pathsep + os.environ["PATH"],
            OCTRYX_DATA_DIR=str(data),
            TMPDIR=str(root),
        )
        for k in (
            "DISPLAY",
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "XAUTHORITY",
        ):
            if k in os.environ:
                env[k] = os.environ[k]
        daemon = subprocess.Popen([BIN / "octryxd"], env=env, cwd=root)
        desktop = None
        try:
            wait_for(lambda: (data / "octryxd.sock").exists())
            observed = []
            server.bind(str(root / "octryxd.sock"))
            server.listen()
            threading.Thread(
                target=proxy, args=(server, data, observed), daemon=True
            ).start()

            def launch():
                observed.clear()
                proc = subprocess.Popen(
                    [app], cwd=root, env=dict(env, OCTRYX_DATA_DIR=str(root))
                )
                try:
                    wait_for(lambda: "approval.list" in observed)
                    return proc
                except Exception:
                    proc.terminate()
                    raise

            desktop = launch()
            for i, src in enumerate(repositories):
                repo = root / f"project-{i}"
                subprocess.run(
                    [
                        "git",
                        "clone",
                        "-q",
                        "--no-local",
                        "--depth=1",
                        str(src.resolve()),
                        repo,
                    ],
                    check=True,
                    env=env,
                )
                revision = subprocess.check_output(
                    ["git", "rev-parse", "--short", "HEAD"],
                    cwd=repo,
                    env=env,
                    text=True,
                ).strip()
                fake = root / f"client-{i}"
                fake.write_text(
                    "#!"
                    + sys.executable
                    + "\nimport os,time\nfrom pathlib import Path\nPath(os.environ['PROBE']).write_text(os.environ['OCTRYX_SESSION_TOKEN'])\ntime.sleep(90)\n"
                )
                fake.chmod(0o700)
                probe = repo / ".pilot"
                config = repo / "octryx.toml"
                if config.is_symlink() or probe.is_symlink() or probe.exists():
                    raise RuntimeError("caminho de teste ocupado")
                config.write_text(f'''[notify]
command=[]
[pause]
grace_seconds=1
[policy]
approval_timeout_seconds=30
[agents.pilot]
command="{fake}"
adapter="claude-code"
env_allow=["PATH","PROBE"]
''')
                rid = f"run-pilot-{i}"
                variables = dict(PATH=env["PATH"], PROBE=str(probe))
                observed.clear()
                rpc(
                    data,
                    "session.spawn",
                    profile="pilot",
                    role="lead",
                    session_id=f"pilot-{i}",
                    workdir=str(repo),
                    cols=100,
                    rows=30,
                    env=variables,
                )
                token = wait_for(lambda: probe.exists() and probe.read_text())
                wait_for(lambda: "run.inspect" in observed)
                # O cliente simulado só aguarda. Nenhum comando do hook é executado.
                with concurrent.futures.ThreadPoolExecutor() as pool:
                    for action in ("approve", "deny"):
                        observed.clear()
                        hook = pool.submit(
                            rpc,
                            data,
                            "hook.report",
                            token=token,
                            harness="claude-code",
                            event="PreToolUse",
                            payload={
                                "tool_name": "Bash",
                                "tool_input": {
                                    "command": f"rm -rf /nonexistent-octryx-outside/missing-{action}"
                                },
                            },
                        )

                        def pending():
                            if hook.done():
                                result = hook.result()
                                raise RuntimeError(
                                    "Hook terminou sem pedido",
                                    result.get("decision", {}).get("action"),
                                )
                            return rpc(data, "approval.list")["pending"]

                        requests = wait_for(pending)
                        wait_for(lambda: "approval.list" in observed)
                        item = requests[0]["approval_id"]
                        subprocess.run(
                            [BIN / "octryx", action, item],
                            cwd=repo,
                            env=env,
                            check=True,
                            stdout=subprocess.DEVNULL,
                        )
                        assert hook.result()["decision"]["action"].lower() == (
                            "allow" if action == "approve" else "deny"
                        )
                        assert not rpc(data, "approval.list")["pending"]

                def intake(version, *args, body=None, success=True):
                    result = subprocess.run(
                        [
                            BIN / "octryx",
                            "--json",
                            "board",
                            "--provedor",
                            "local",
                            "--versao",
                            str(version),
                            *args,
                        ],
                        input=json.dumps(body),
                        cwd=repo,
                        env=env,
                        text=True,
                        capture_output=True,
                        timeout=15,
                    )
                    if (result.returncode == 0) != success:
                        raise RuntimeError(args[0], result.stderr[:240])
                    return json.loads(result.stdout) if success else None

                fields = dict(
                    title="Piloto local",
                    objective="Validar o contrato",
                    scope="src",
                    validation="touch NUNCA_EXECUTAR",
                )
                draft = intake(0, "salvar", body=fields)
                key = draft["selected"]
                assert draft["drafts"][0]["stage"] == "bloqueada"
                intake(1, "iniciar", key, success=False)
                fields["acceptance"] = "O agente recebe apenas o contrato"
                intake(1, "salvar", "--id", key, body=fields)
                intake(2, "iniciar", key)
                handoff = ["delegar", key, "--run", rid, "--permitir", "src/**", "--recurso", "db:piloto"]
                intake(3, *handoff, success=False)
                handoff.extend(["--check", "git diff --check"])
                preview = intake(3, *handoff)
                assert preview["task"]["checks"] == ["git diff --check"]
                intake(3, *handoff, "--check", "false", "--confirmar",
                       preview["confirmation"], success=False)
                intake(3, *handoff, "--confirmar", "invalid", success=False)
                delivered = intake(3, *handoff, "--confirmar", preview["confirmation"])
                assert delivered["task_id"] == preview["task"]["id"]
                assert not (repo / "NUNCA_EXECUTAR").exists()
                before = rpc(data, "run.delivery", run_id=rid)
                assert before["usage"]["uncached_tokens"] is None
                rpc(
                    data,
                    "session.usage",
                    session_id=f"pilot-{i}",
                    usage=dict(
                        tokens=dict(input=100, cached=60, output=10),
                        credits_milli=125,
                    ),
                )
                report = rpc(data, "run.delivery", run_id=rid)
                assert report["usage"]["uncached_tokens"] == 50 and report["usage"]["credits_milli"] == 125
                plan = report["nodes"]
                assert plan[0]["resources"] == ["db:piloto"] and not plan[0]["reserved"]
                print("Plano do board confirmado no daemon", flush=True)
                rpc(data, "run.pause", run_id=rid, reason="user_pause")
                desktop.terminate()
                desktop.wait(timeout=10)
                daemon.terminate()
                daemon.wait(timeout=10)
                daemon = subprocess.Popen([BIN / "octryxd"], env=env, cwd=root)
                wait_for(lambda: (data / "octryxd.sock").exists())
                desktop = launch()
                run = rpc(data, "run.get", run_id=rid)
                assert run["status"] == "PAUSED"
                recovered = rpc(data, "run.delivery", run_id=rid)
                assert recovered["nodes"] == plan and recovered["usage"] == report["usage"]
                stamp = run["manifest"]["paused_at"]
                rpc(
                    data,
                    "run.resume",
                    run_id=rid,
                    expected_paused_at=stamp,
                    cols=100,
                    rows=30,
                    env=variables,
                )
                assert rpc(data, "run.get", run_id=rid)["status"] == "ACTIVE"
                resumed = rpc(data, "run.delivery", run_id=rid)["usage"]
                assert resumed["uncached_tokens"] == 50 and resumed["credits_milli"] == 125
                rpc(data, "run.pause", run_id=rid, reason="user_pause")
                new = rpc(data, "run.get", run_id=rid)["manifest"]["paused_at"]
                assert new != stamp
                assert (
                    rpc(data, "run.end", run_id=rid, expected_paused_at=new)["status"]
                    == "ENDED"
                )
                print(
                    src.resolve().name,
                    revision,
                    "OK · aprovação, negativa, pausa, reabertura, retomada e fim",
                    flush=True,
                )
        finally:
            for process in [desktop, daemon]:
                if process and process.poll() is None:
                    process.terminate()
                    process.wait(timeout=10)


if __name__ == "__main__":
    if len(sys.argv) < 4:
        sys.exit("Uso: pilot.py <binário desktop> <repo A> <repo B>")
    pilot(Path(sys.argv[1]).resolve(), list(map(Path, sys.argv[2:])))

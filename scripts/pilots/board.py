"""Exercita o CLI e o contrato de conector com HOME, cofre e servidor descartáveis."""

import json
import os
from pathlib import Path
import socketserver
import subprocess
import sys
import threading
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "connectors"))
from rest import Handler, Rest


class Fake(Rest):
    def __init__(self):
        super().__init__(
            dict(
                base="https://example.org/tasks",
                board="area-1",
                group="sprint",
                account="a",
                user="u",
                name="Piloto",
                id="uuid",
                title="headline",
                revision="etag",
                columns=["desc", "state"],
                writable_status="state",
                items="records",
                next="after",
            ),
            "",
        )
        self.ticket = dict(
            uuid="BUG-7",
            headline="Teste privado",
            etag="v1",
            state="Pendente",
            desc="Corrigir cálculo",
        )
        self.writes = 0
        self.loss = False
        self.limited = False

    def request(self, suffix, **kwargs):
        if self.limited:
            from urllib.error import HTTPError

            raise HTTPError(
                "https://example.org", 429, "limite", {"Retry-After": "3"}, None
            )
        if kwargs:
            assert kwargs["revision"] == self.ticket["etag"]
            assert kwargs["key"]
            self.writes += 1
            self.ticket.update(kwargs["patch"], etag=f"published-{self.writes}")
            if self.loss:
                self.loss = False
                raise TimeoutError()
        if suffix.startswith("?"):
            if "cursor=" in suffix:
                return {"records": [], "after": None}
            return {"records": [self.ticket], "after": "page2"}
        return self.ticket


def main():
    root = Path(os.environ["HOME"]) / "project"
    root.mkdir()
    subprocess.run(["git", "init", "-q", root], check=True)
    data = Path(os.environ["OCTRYX_DATA_DIR"])

    def local(version, *args, body=None):
        response = subprocess.run(
            ["octryx", "--json", "board", "--versao", str(version), *args],
            cwd=root,
            capture_output=True,
            text=True,
            input=json.dumps(body),
            check=True,
        )
        return json.loads(response.stdout)

    saved = local(0, "salvar", body={"title": "Rascunho confidencial"})
    assert not saved["encrypted"]
    protected = local(saved["version"], "proteger")
    assert protected["encrypted"]
    restored = local(protected["version"], "listar")
    assert restored["drafts"] == saved["drafts"]
    files = list(data.rglob("state.v1"))
    assert files and all(b"Rascunho confidencial" not in f.read_bytes() for f in files)

    sock = data / "connectors" / "fixture.sock"
    sock.parent.mkdir(parents=True, mode=0o700)
    api = Fake()
    with socketserver.UnixStreamServer(str(sock), Handler) as server:
        server.api = api
        threading.Thread(target=server.serve_forever, daemon=True).start()
        state = {"version": 0}

        def call(*args, body=None, error=None):
            nonlocal state
            r = subprocess.run(
                [
                    "octryx",
                    "--json",
                    "board",
                    "--provedor",
                    "fixture",
                    "--versao",
                    str(state["version"]),
                    *args,
                ],
                input=json.dumps(body),
                text=True,
                capture_output=True,
                cwd=root,
                timeout=30,
            )
            if error:
                assert r.returncode and error in r.stderr, (args, r.stderr)
                call("listar")
            else:
                assert not r.returncode, (args, r.stderr)
                state = json.loads(r.stdout)

        def sync():
            call("sincronizar")
            assert state["more"] and state["stale"]
            call("sincronizar")
            assert not state["more"] and not state["stale"]

        call(
            "conectar",
            "--board",
            "area-1",
            "--grupo",
            "sprint",
            "--descricao",
            "desc",
            "--aceite",
            "criteria",
            "--status",
            "state",
        )
        assert state["connection"]["missing"] == ["criteria"]
        assert state["encrypted"] and state["retention_days"] == 30
        call("retencao", "0", error="365")
        call("retencao", "7")
        call("listar")
        assert state["retention_days"] == 7
        sync()
        item = "BUG-7"
        call("importar", item)
        call("importar", item)
        assert len(state["drafts"]) == 1
        call("iniciar", item, error="Repositório bloqueado")
        (root / "README.md").write_text("Projeto de teste\ncargo test")
        call("iniciar", item, error="instruções do agente")
        (root / "AGENTS.md").write_text("Altere somente os arquivos da tarefa.")
        call("iniciar", item, error="critério")
        fields = state["drafts"][0]["fields"]
        fields.update(acceptance="7+2=9", scope="src", validation="teste unitário")
        call("salvar", "--id", item, body=fields)
        call("iniciar", item)
        call("previa", item, "Feito", error="escrita")
        call("escrita", "ativar")
        call("previa", item, "Feito")
        api.ticket.update(etag="v2", state="Outra edição")
        call(
            "publicar",
            item,
            "Feito",
            "--confirmar",
            state["preview"]["confirmation"],
            error="conflito",
        )
        assert api.writes == 0
        time.sleep(max(0, state["retry_at"] - time.time() + 0.2))
        sync()
        call("importar", item)
        assert state["drafts"][0]["fields"]["acceptance"] == "7+2=9"
        call("previa", item, "Feito")
        api.loss = True
        call(
            "publicar",
            item,
            "Feito",
            "--confirmar",
            state["preview"]["confirmation"],
            error="recusou",
        )
        assert state["pending"] and api.writes == 1
        time.sleep(max(0, state["retry_at"] - time.time() + 0.2))
        call("reconciliar")
        assert state["last_receipt"]["to"] == "Feito" and api.writes == 1
        api.limited = True
        call("sincronizar", error="recusou")
        assert state["retry_at"] >= int(time.time()) + 2
        prior = state["calls"]
        call("sincronizar", error="aguarde")
        assert state["calls"] == prior
        server.shutdown()
        call("listar")
        assert state["stale"] and state["drafts"]
        assert all(
            b"Teste privado" not in f.read_bytes() for f in data.rglob("state.v1")
        )
        print(
            "OK · REST, paginação, critérios, edição concorrente, resposta perdida, 429, cache e reconciliação com uma escrita"
        )


if __name__ == "__main__":
    main()

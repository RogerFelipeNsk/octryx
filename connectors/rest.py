"""Adaptador de referência para coleções REST paginadas. A API e o segredo ficam fora do checkout."""

import argparse
import json
import os
from pathlib import Path
import socketserver
import sys
from urllib.parse import quote, urlencode, urlsplit
from urllib.request import build_opener, HTTPRedirectHandler, Request, ProxyHandler
from urllib.error import HTTPError


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Rest:
    def __init__(self, config, token):
        self.cfg = config
        u = urlsplit(config["base"])
        if u.scheme != "https" or not u.hostname or u.username or u.query or u.fragment:
            raise ValueError("A base da API requer HTTPS")
        self.token = token
        self.http = build_opener(NoRedirect(), ProxyHandler({}))

    def request(self, suffix, *, patch=None, revision=None, key=None):
        headers = {"Accept": "application/json"}
        if self.token:
            headers["Authorization"] = "Bearer " + self.token
        if patch is not None:
            headers.update(
                {
                    "Content-Type": "application/json",
                    "If-Match": revision,
                    "Idempotency-Key": key,
                }
            )
        request = Request(
            self.cfg["base"].rstrip("/") + suffix,
            headers=headers,
            data=json.dumps(patch).encode() if patch is not None else None,
            method="PATCH" if patch is not None else "GET",
        )
        with self.http.open(request, timeout=10) as response:
            data = response.read(8 * 1024 * 1024 + 1)
            if len(data) > 8 * 1024 * 1024:
                raise ValueError("página grande")
            return json.loads(data)

    def handle(self, req):
        cfg = self.cfg
        m = req["map"] if req["op"] == "connect" else req["connection"]["map"]
        if (m["board"], m["group"]) != (cfg["board"], cfg["group"]):
            raise ValueError("origem divergente")
        identity = {k: cfg[k] for k in ("account", "user", "board", "group")}
        if req["op"] != "connect" and any(
            req["connection"][k] != cfg[k] for k in ("account", "user")
        ):
            raise ValueError("identidade divergente")

        def card(v):
            def get(k):
                value = v.get(k)
                return str(value) if value is not None else ""

            return dict(
                id=str(v[cfg["id"]]),
                revision=str(v[cfg["revision"]]),
                status=get(m["status"]),
                fields=dict(
                    title=get(cfg["title"]),
                    objective=get(m["description"]),
                    acceptance=get(m["acceptance"]),
                    owner=get(m["owner"]),
                ),
            )

        writable = bool(
            cfg.get("writable_status") and m["status"] == cfg["writable_status"]
        )
        if req["op"] == "connect":
            self.request("?limit=1")
            return dict(
                **identity,
                name=cfg["name"],
                can_publish=writable,
                missing=[
                    m[k]
                    for k in ("description", "acceptance", "owner", "status")
                    if m[k] and m[k] not in cfg["columns"]
                ],
            )
        if req["op"] == "page":
            params = {"limit": req["limit"]}
            if req["cursor"] is not None:
                params["cursor"] = req["cursor"]
            page = self.request("?" + urlencode(params))
            return dict(
                **identity,
                items=[card(v) for v in page[cfg["items"]]],
                cursor=page.get(cfg["next"]),
            )
        item = req["id"]
        if item in ("", ".", ".."):
            raise ValueError("item inválido")
        suffix = "/" + quote(item, safe="")
        if req["op"] == "item":
            return dict(**identity, item=card(self.request(suffix)))
        if req["op"] == "publish" and writable and req["connection"]["write"]:
            result = self.request(
                suffix,
                patch={m["status"]: req["status"]},
                revision=req["expected_revision"],
                key=req["idempotency_key"],
            )
            return dict(**identity, id=str(result[cfg["id"]]))
        raise ValueError("operação indisponível")


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        self.connection.settimeout(15)
        response = {"protocol": 1, "ok": False}
        try:
            message = json.loads(self.rfile.readline(65536))
            if message["protocol"] == 1:
                response.update(self.server.api.handle(message["request"]))
                response["ok"] = True
        except HTTPError as exc:
            retry = exc.headers.get("Retry-After", "")
            if retry.isdigit():
                response["retry_after"] = int(retry)
        except Exception:
            pass  # Nenhuma credencial, URL privada ou corpo de erro no IPC.
        self.wfile.write(json.dumps(response).encode() + b"\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("socket", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    args.socket.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if args.socket.parent.stat().st_mode & 0o077 or args.socket.parent.is_symlink():
        parser.error("use um diretório privado")
    if sys.stdin.isatty():
        parser.error("forneça a credencial por stdin, ou redirecione a entrada vazia")
    api = Rest(json.loads(args.config.read_text()), sys.stdin.readline(8192).strip())
    with socketserver.UnixStreamServer(str(args.socket), Handler) as server:
        server.api = api
        try:
            server.serve_forever()
        finally:
            args.socket.unlink(missing_ok=True)


if __name__ == "__main__":
    main()

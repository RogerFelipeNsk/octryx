"""Piloto local de recuperação de seções Markdown para o operador."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import unicodedata

MAX_BYTES = 512 * 1024


def termos(texto):
    normal = unicodedata.normalize("NFD", texto.casefold())
    return set(
        re.findall(
            r"[a-z0-9_]{2,}", "".join(c for c in normal if not unicodedata.combining(c))
        )
    )


def secoes(texto):
    titulo, inicio, corpo = "", 1, []
    for n, linha in enumerate(texto.splitlines(), 1):
        if re.match(r"^#{1,6} +", linha):
            if corpo:
                yield inicio, termos(titulo), termos(" ".join(corpo)), "\n".join(corpo)
            titulo, inicio, corpo = linha, n, []
        corpo.append(linha)
    if corpo:
        yield inicio, termos(titulo), termos(" ".join(corpo)), "\n".join(corpo)


def unidades(caminho, texto):
    if caminho.lower().endswith(".md"):
        yield from secoes(texto)
        return
    # Apenas tipo, nome e linha. O corpo e os valores padrão ficam no arquivo.
    padrao = re.compile(
        r"^\s*(?:(?:pub(?:\(crate\))?|async|export|default)\s+)*(fn|struct|enum|class|def|function|func|interface|type)\s+([a-zA-Z_]\w*)"
    )
    for numero, linha in enumerate(texto.splitlines(), 1):
        match = padrao.match(linha)
        if match:
            titulo = " ".join(match.groups())
            indices = termos(titulo) | termos(titulo.replace("_", " "))
            yield numero, indices, indices, titulo


def ler(raiz, caminho):
    # A autorização é para o arquivo explícito desta worktree. Não seguir links.
    p = Path(caminho)
    if (
        p.is_absolute()
        or p.suffix.lower() not in (".md", ".py", ".rs", ".ts", ".go")
        or any(c.startswith(".") for c in p.parts)
        or str(p) != caminho
    ):
        raise ValueError("fonte inválida")
    fd = os.open(raiz, os.O_RDONLY | os.O_DIRECTORY)
    try:
        for parte in p.parts[:-1]:
            prox = os.open(
                parte, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd
            )
            os.close(fd)
            fd = prox
        with os.fdopen(
            os.open(p.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd),
            "rb",
        ) as f:
            info = os.fstat(f.fileno())
            if (
                not stat.S_ISREG(info.st_mode)
                or info.st_nlink != 1
                or info.st_size > MAX_BYTES
            ):
                raise ValueError("fonte inválida")
            dados = f.read(MAX_BYTES + 1)
            if len(dados) > MAX_BYTES:
                raise ValueError("fonte grande")
            return dados
    finally:
        os.close(fd)


class Indice:
    def __init__(self, raiz, fontes):
        self.raiz = raiz.resolve()
        self.fontes = sorted(set(fontes))
        if not 1 <= len(self.fontes) <= 16:
            raise ValueError("selecione de 1 a 16 documentos")
        self.cache = {}
        self.enviados = set()

    def buscar(self, consulta, limite=1200, repetir=False):
        if (
            not isinstance(consulta, str)
            or len(consulta) > 256
            or type(limite) is not int
            or not 1 <= limite <= 4000
        ):
            raise ValueError("consulta inválida")
        palavras = termos(consulta)
        if not palavras:
            raise ValueError("consulta vazia")
        candidatos = []
        atualizados = indisponiveis = 0
        for caminho in self.fontes:
            try:
                dados = ler(self.raiz, caminho)
                revisao = hashlib.sha256(dados).hexdigest()
                if self.cache.get(caminho, (None,))[0] != revisao:
                    self.cache[caminho] = (
                        revisao,
                        list(unidades(caminho, dados.decode("utf-8"))),
                    )
                    atualizados += 1
                    self.enviados = {k for k in self.enviados if k[0] != caminho}
            except (OSError, ValueError):
                self.cache.pop(caminho, None)
                indisponiveis += 1
                continue
            for linha, titulo, termos_secao, texto in self.cache[caminho][1]:
                if palavras <= termos_secao:
                    candidatos.append(
                        (-len(palavras & titulo), caminho, linha, revisao, texto)
                    )
        resultados, saldo = [], limite
        for _, fonte, linha, rev, texto in sorted(candidatos)[:3]:
            chave = (fonte, rev, linha)
            item = dict(fonte=fonte, linha=linha, revisao=rev[:12])
            if not repetir and chave in self.enviados:
                item["repetida"] = True
            else:
                item["trecho"] = texto[:saldo]
                item["truncado"] = len(texto) > saldo
                if not item["truncado"]:
                    self.enviados.add(chave)
                saldo -= len(item["trecho"])
            resultados.append(item)
            if not saldo:
                break
        return dict(
            resultados=resultados,
            caracteres=limite - saldo,
            reindexados=atualizados,
            indisponiveis=indisponiveis,
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fonte", action="append", required=True)
    parser.add_argument(
        "--limite", type=int, default=1200, help="caracteres de trechos por consulta"
    )
    parser.add_argument("--repetir", action="store_true")
    parser.add_argument("--teto", type=int, default=4000)
    parser.add_argument("--raiz", type=Path, required=True)
    parser.add_argument("consultas", nargs="+")
    args = parser.parse_args()
    indice = Indice(args.raiz, args.fonte)
    saldo = args.teto
    if not 1 <= saldo <= 64000 or not 1 <= args.limite <= 4000:
        raise ValueError("orçamento inválido")
    for consulta in args.consultas:
        if not saldo:
            print(json.dumps({"estado": "limite_atingido", "caracteres": 0}))
            break
        result = indice.buscar(consulta, min(saldo, args.limite), args.repetir)
        saldo -= result["caracteres"]
        result["saldo_caracteres"] = saldo
        print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.CalledProcessError):
        sys.exit("Confira a worktree, as fontes e a consulta.")

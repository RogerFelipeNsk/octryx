#!/usr/bin/env python3
"""Medição local por onda do Codex e comparação de entregas da EXEC-021."""

import argparse
from datetime import datetime, timezone
import json
import math
import os
from pathlib import Path
import re
from fractions import Fraction
from statistics import median
import sys
import time


def instante(texto):
    valor = datetime.fromisoformat(texto.replace("Z", "+00:00"))
    if valor.tzinfo is None:
        raise ValueError("informe o fuso horário")
    return valor.astimezone(timezone.utc)


def numero(valor):
    return type(valor) in (int, float) and math.isfinite(valor)


def limites(payload, agora):
    resultado = {}
    for nome in ("primary", "secondary"):
        janela = (payload.get("rate_limits") or {}).get(nome) or {}
        usado = janela.get("used_percent")
        fim = janela.get("resets_at")
        minutos = janela.get("window_minutes")
        if fim is not None and not numero(fim):
            continue
        if numero(usado) and 0 <= usado <= 100 and (fim is None or fim > agora):
            resultado[nome] = {
                "saldo": 100 - usado,
                "minutos": minutos if numero(minutos) else None,
                "reinicio": fim,
            }
    return resultado


PAPEIS = ("lead", "worker", "revisor")
AVISOS = {
    10: "Saldo de até 10%. Avise o usuário e consolide a retomada.",
    20: "Saldo de até 20%. Evite novas frentes e prepare a retomada.",
    30: "Saldo de até 30%. Limite a uma frente.",
}


def faixa(saldo):
    return next((n for n in AVISOS if saldo <= n), None)


def alertar(janelas, emitidos):
    """Memoriza a faixa mais grave por janela, mesmo se a leitura oscilar."""
    novos = {}
    for nome, janela in janelas.items():
        atual = faixa(janela["saldo"])
        chave = (nome, janela["reinicio"])
        if atual is not None and atual < emitidos.get(chave, 100):
            emitidos[chave] = atual
            novos[nome] = atual
    if not novos:
        return None
    grave = min(novos.values())
    return dict(faixa=grave, janelas=[k for k, v in novos.items() if v == grave])


def decidir(janelas):
    saldo = min((v["saldo"] for v in janelas.values()), default=None)
    if saldo is None:
        return "indisponivel", 1
    if saldo <= 10:
        return "alerta", 0
    if saldo <= 20:
        return "retomada", 0
    if saldo <= 30 or len(janelas) < 2:
        return "economia", 1
    return "normal", 2


def contadores(info):
    dados = info.get("total_token_usage") or {}
    valores = tuple(dados.get(k) for k in (
        "input_tokens", "cached_input_tokens", "output_tokens"
    ))
    if None in valores:
        return None
    if (not all(type(n) is int and n >= 0 for n in valores)
            or valores[1] > valores[0]):
        raise ValueError("contadores inválidos")
    return valores


class Sessao:
    """Lê somente o trecho novo a cada atualização do monitor."""

    def __init__(self, inicio, fim, papel=None, exige_pai=True):
        self.papel = papel
        self.exige_pai = exige_pai
        self.inicio, self.fim = inicio, fim
        self.identificador = None
        self.pai = None
        self.posicao = 0
        self.base = (0, 0, 0)
        self.ultimo = None
        self.amostras = 0
        self.inicial = None
        self.contexto = None
        self.janelas = {}
        self.data_limites = None
        self.chamadas = self.caracteres = 0
        self.incompleto = False

    def ler(self, arquivo):
        with arquivo.open("rb") as fluxo:
            if fluxo.seek(0, 2) < self.posicao:
                raise ValueError("histórico truncado")
            fluxo.seek(self.posicao)
            while True:
                linha = fluxo.readline()
                if not linha:
                    break
                try:
                    evento = json.loads(linha)
                except ValueError:
                    if not linha.endswith(b"\n"):
                        break  # Escrita concorrente, tentar de novo na próxima leitura.
                    raise ValueError("registro inválido") from None
                self.registrar(evento)
                self.posicao = fluxo.tell()

    def registrar(self, evento):
        tipo = evento.get("type")
        dados = evento.get("payload") or {}
        if tipo == "session_meta":
            if self.identificador and self.identificador != dados["id"]:
                raise ValueError("identificadores conflitantes")
            self.identificador = dados["id"]
            origem = dados.get("source")
            if isinstance(origem, dict):
                self.pai = origem.get("subagent", {}).get("thread_spawn", {}).get("parent_thread_id")
            return
        if tipo not in ("event_msg", "response_item"):
            return
        data = instante(evento["timestamp"])
        if self.fim and data > self.fim:
            return
        anterior = self.inicio and data < self.inicio
        if tipo == "response_item":
            if not anterior and dados.get("type") in ("custom_tool_call_output", "function_call_output"):
                self.chamadas += 1
                self.caracteres += len(str(dados.get("output", "")))
            return
        if dados.get("type") != "token_count":
            return
        if dados.get("rate_limits"):
            self.janelas = limites(dados, data.timestamp())
            self.data_limites = data
        info = dados.get("info")
        if not info:
            return
        atual = contadores(info)
        if atual is None:
            self.incompleto = True
            return
        if anterior:
            self.base = atual
            return
        delta = [n - v for n, v in zip(atual, self.ultimo or self.base)]
        if min(delta) < 0 or delta[1] > delta[0]:
            self.incompleto = True
        self.ultimo = atual
        self.amostras += 1
        chamada = info.get("last_token_usage") or {}
        if self.amostras == 1:
            entrada = chamada.get("input_tokens")
            self.inicial = entrada if type(entrada) is int else None
        janela = info.get("model_context_window")
        tamanho = chamada.get("total_tokens")
        if numero(janela) and janela > 0 and numero(tamanho):
            self.contexto = round(100 * tamanho / janela, 1)

    def resumo(self):
        volume = None
        if self.ultimo and not self.incompleto:
            entrada, cache, saida = (n - v for n, v in zip(self.ultimo, self.base))
            volume = dict(entrada_sem_cache=entrada - cache, cache=cache, saida=saida,
                          volume=entrada - cache + saida)
        return dict(tokens=volume, amostras=self.amostras, primeira_entrada=self.inicial,
                    contexto_percentual=self.contexto, retornos=self.chamadas,
                    caracteres=self.caracteres)


def consolidar(partes):
    cobertura = {}
    por_papel = dict.fromkeys(PAPEIS)
    revisoes = 0
    for parte in partes:
        papel = parte["papel"]
        if papel == "revisor":
            revisoes += 1
            parte["tentativa"] = revisoes
        cliente = cobertura.setdefault(parte["cliente"], dict(informadas=0, medidas=0))
        cliente["informadas"] += 1
        cliente["medidas"] += int(parte["tokens"] is not None)
    for papel in PAPEIS:
        grupo = [p["tokens"] for p in partes if p["papel"] == papel]
        if grupo and all(grupo):
            por_papel[papel] = sum(t["volume"] for t in grupo)
    return cobertura, por_papel


def resumir(sessoes, agora, emitidos=None, ausentes=()):
    principal = sessoes[0]
    ids = {s.identificador for s in sessoes}
    if not all(ids) or len(ids) != len(sessoes):
        raise ValueError("sessão repetida ou ausente")
    partes = []
    for i, sessao in enumerate(sessoes):
        if i and sessao.pai != principal.identificador and (sessao.exige_pai or sessao.pai is not None):
            raise ValueError("agente de outra sessão")
        parte = sessao.resumo()
        funcao = sessao.papel or ("worker" if i else "lead")
        parte.update(papel=funcao, cliente="codex",
                     origem="token_count.info.total_token_usage" if parte["tokens"] else "indisponivel")
        partes.append(parte)
    for funcao, cliente in ausentes:
        partes.append(dict(papel=funcao, cliente=cliente, tokens=None, origem="indisponivel"))
    cobertura, por_papel = consolidar(partes)
    total = None
    if all(p["tokens"] is not None for p in partes):
        total = sum(p["tokens"]["volume"] for p in partes)
    janelas = {k: v for k, v in principal.janelas.items()
               if v["reinicio"] is None or v["reinicio"] > agora.timestamp()}
    modo, maximo = decidir(janelas)
    avisos = []
    if total is None:
        avisos.append("Contagem incompleta ou reiniciada. Medição inconclusiva.")
    alerta = alertar(janelas, {} if emitidos is None else emitidos)
    if modo == "indisponivel":
        avisos.append("Cota indisponível.")
    if (principal.contexto or 0) >= 70:
        avisos.append("Prepare um resumo de retomada.")
    if principal.caracteres > 60000:
        avisos.append("Revise leituras repetidas e resuma os logs.")
    if any((p.get("primeira_entrada") or 0) > 20000 for p in partes[1:]):
        avisos.append("Revise o contexto inicial dos agentes.")
    if alerta:
        avisos.append(AVISOS[alerta["faixa"]])
    return dict(volume=total, sessoes=partes, janelas=janelas, modo=modo,
                alerta=alerta, cobertura=cobertura, volume_por_papel=por_papel,
                max_agentes_simultaneos=maximo, avisos=avisos,
                leitura=principal.data_limites.isoformat() if principal.data_limites else None)


def metricas(registros, aceitas=None):
    """Agrega uma única fotografia por sessão da mesma execução."""
    grupos, vistos = {}, set()
    if not registros or len({r["run_id"] for r in registros}) != 1:
        raise ValueError("informe uma execução")
    for r in registros:
        sid = r["session_id"]
        if not sid or sid in vistos:
            raise ValueError("sessão ausente ou repetida")
        vistos.add(sid)
        chave = (r["client"], r["function"])
        g = grupos.setdefault(chave, dict(cliente=chave[0], funcao=chave[1],
            sessoes=0, sem_telemetria=0, entrada_sem_cache=0, cache=0, saida=0,
            creditos_mili_declarados=0, com_creditos=0, ativos_ms=0, duracao_ms=0,
            esperas_vazias=0, repetidas=0, tentativas=0, retrabalho=0))
        g["sessoes"] += 1
        g["ativos_ms"] += r["active_ms"]
        g["duracao_ms"] += sum(r["state_durations_ms"].values())
        g["tentativas"] += r["attempts"]
        g["retrabalho"] += r["rework"]
        g["repetidas"] += r["traffic"]["repeated_bodies"]
        g["esperas_vazias"] += sum(c["empty_waits"] for c in r["traffic"]["channels"].values())
        uso = r["usage"] or {}
        if uso.get("credits_milli") is not None:
            g["creditos_mili_declarados"] += uso["credits_milli"]
            g["com_creditos"] += 1
        t = uso.get("tokens")
        if t is None:
            g["sem_telemetria"] += 1
        else:
            if not 0 <= t["cached"] <= t["input"] or t["output"] < 0:
                raise ValueError("contadores inválidos")
            g["entrada_sem_cache"] += t["input"] - t["cached"]
            g["cache"] += t["cached"]
            g["saida"] += t["output"]
    completa = all(not g["sem_telemetria"] for g in grupos.values())
    resultado = dict(grupos=list(grupos.values()), completa=completa)
    if aceitas is not None:
        if type(aceitas) is not int or aceitas < 0:
            raise ValueError("quantidade de tarefas aceitas inválida")
        volume = sum(g["entrada_sem_cache"] + g["saida"] for g in grupos.values())
        resultado.update(aceitas_informadas=aceitas,
                         volume_por_aceita=round(volume / aceitas, 2) if completa and aceitas else None)
    return resultado


def exportar(resumo):
    t = resumo["sessoes"][0]["tokens"]
    dados = {}
    if t:
        dados["tokens"] = dict(input=t["entrada_sem_cache"] + t["cache"],
                               cached=t["cache"], output=t["saida"])
    validas = [j for j in resumo["janelas"].values() if j["reinicio"] is not None]
    if validas:
        janela = min(validas, key=lambda j: j["saldo"])
        dados["account"] = dict(remaining_percent=int(janela["saldo"]),
                                resets_at=int(janela["reinicio"]))
    if not dados:
        raise ValueError("sem telemetria")
    return dados


def avaliar(pares):
    if not isinstance(pares, list):
        raise ValueError("lista esperada")
    campo_volume = "entrada_sem_cache" if any(
        "entrada_sem_cache" in p.get(k, {}) for p in pares for k in ("referencia", "piloto")
    ) else "volume"
    vistos = set()
    economias, tempos = [], []
    qualidade = True
    for par in pares:
        chave = par["par"]
        if type(chave) is not int or chave <= 0 or chave in vistos:
            raise ValueError("par inválido ou repetido")
        vistos.add(chave)
        if par["comparavel"] is not True:
            continue
        referencia, piloto = par["referencia"], par["piloto"]
        for etapa in (referencia, piloto):
            for campo in (campo_volume, "aceites", "segundos_ativos"):
                if type(etapa[campo]) is not int or etapa[campo] < 0:
                    raise ValueError("contagem inválida")
        if not all(etapa[k] for etapa in (referencia, piloto)
                   for k in (campo_volume, "aceites", "segundos_ativos")):
            continue
        qualidade &= piloto["checks_ok"] is True and piloto["retrabalho_contexto"] is False
        razao = Fraction(referencia["aceites"], piloto["aceites"])
        economias.append(100 * (1 - piloto[campo_volume] * razao / referencia[campo_volume]))
        tempos.append(100 * (piloto["segundos_ativos"] * razao / referencia["segundos_ativos"] - 1))
    estado = "inconclusivo"
    if len(economias) >= 3 and len(economias) == len(pares):
        passou = (qualidade and median(economias) >= 30 and median(tempos) <= 20)
        estado = "aprovado" if passou else "revisar"
    return dict(estado=estado, metrica=campo_volume, pares_validos=len(economias),
                economias=[round(float(n), 2) for n in economias],
                tempos=[round(float(n), 2) for n in tempos],
                economia_mediana=round(float(median(economias)), 2) if economias else None,
                tempo_mediano=round(float(median(tempos)), 2) if tempos else None)


def orientar(resumo, limite=None, compacto=False):
    """Só usa contadores locais. Uma medição parcial nunca autoriza gasto."""
    partes = resumo["sessoes"]
    total = resumo["volume"]
    if limite is not None:
        estado = ("indisponivel" if total is None else
                  "atingido" if total >= limite else
                  "atencao" if total * 5 >= limite * 4 else "normal")
        resumo["orcamento"] = dict(limite=limite, estado=estado,
                                    restante=None if total is None else max(0, limite - total))
        if estado == "atingido":
            resumo["avisos"].append("Limite atingido. Registre a retomada antes de continuar.")
        elif estado == "atencao":
            resumo["avisos"].append("80% do orçamento usado. Reduza leituras e prepare a retomada.")
    if not compacto:
        return resumo
    return dict(volume=total, por_papel={p: total if p == "agregado" else resumo["volume_por_papel"][p]
                                        for p in sorted({s["papel"] for s in partes})},
                contexto_pct=partes[0]["contexto_percentual"],
                caracteres_ferramentas=sum(p.get("caracteres", 0) for p in partes),
                modo=resumo["modo"], max_agentes=resumo["max_agentes_simultaneos"],
                orcamento=resumo.get("orcamento"), avisos=resumo["avisos"])


def arquivo_atual():
    chave = os.environ.get("CODEX_THREAD_ID", "")
    if not re.fullmatch(r"[a-fA-F0-9-]{32,36}", chave):
        raise ValueError("informe --sessao")
    base = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
    arquivos = list(base.glob(f"sessions/*/*/*/*-{chave}.jsonl"))
    if len(arquivos) != 1:
        raise ValueError("sessão local indisponível")
    return arquivos[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    comandos = parser.add_subparsers(dest="comando", required=True)
    leitura = comandos.add_parser("metricas", help="agrupa arquivos de sessions metrics")
    leitura.add_argument("--aceitas", type=int, help="quantidade de tarefas aceitas na mesma execução")
    leitura.add_argument("arquivos", nargs="+", type=Path)
    onda = comandos.add_parser("onda", help="mede a sessão atual ou arquivos explícitos")
    onda.add_argument("--compacto", action="store_true", help="resumo curto por função para o orquestrador")
    onda.add_argument("--orcamento", type=int, metavar="TOKENS", help="alertar a 80%% e 100%% do volume sem cache")
    onda.add_argument("--exportar", action="store_true", help="JSON cumulativo para sessions usage")
    onda.add_argument("--sessao", type=Path, help="JSONL do orquestrador")
    onda.add_argument("--agente", type=Path, action="append", default=[])
    onda.add_argument("--papel", choices=PAPEIS, default="lead", help="papel da raiz")
    onda.add_argument("--worker", type=Path, action="append", default=[])
    onda.add_argument("--revisor", type=Path, action="append", default=[])
    onda.add_argument("--sem-telemetria", nargs=2, metavar=("PAPEL", "CLIENTE"),
                      action="append", default=[])
    onda.add_argument("--continuo", action="store_true", help="mantém --vigiar após 10%%")
    onda.add_argument("--agregado", action="store_true", help="a raiz já contabiliza os filhos")
    onda.add_argument("--inicio", type=instante, help="ISO 8601 com fuso")
    onda.add_argument("--fim", type=instante, help="ISO 8601 com fuso")
    onda.add_argument("--vigiar", action="store_true", help="avisa nas mudanças de faixa")
    comparar = comandos.add_parser("avaliar", help="avalia pares de tarefas")
    comparar.add_argument("arquivo", type=Path)
    args = parser.parse_args()
    if args.comando == "metricas":
        print(json.dumps(metricas([json.loads(p.read_text(encoding="utf-8")) for p in args.arquivos], args.aceitas)))
        return
    if args.comando == "avaliar":
        print(json.dumps(avaliar(json.loads(args.arquivo.read_text(encoding="utf-8")))))
        return
    if args.orcamento is not None and args.orcamento <= 0:
        parser.error("--orcamento deve ser positivo")
    if args.exportar and (args.compacto or args.orcamento is not None):
        parser.error("--exportar não aceita --compacto ou --orcamento")
    if args.exportar and (args.agregado or args.inicio or args.fim or args.vigiar or
                         args.worker or args.revisor or args.agente or args.sem_telemetria):
        parser.error("--exportar exige uma única sessão completa")
    if args.continuo and not args.vigiar:
        parser.error("--continuo exige --vigiar")
    for papel, cliente in args.sem_telemetria:
        if papel not in PAPEIS or not re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", cliente):
            parser.error("papel ou nome curto do cliente inválido")
    if args.agregado and (args.agente or args.worker or args.revisor or args.sem_telemetria):
        parser.error("não some agentes a uma contagem agregada")
    if args.fim and (args.vigiar or (args.inicio and args.fim <= args.inicio)):
        parser.error("intervalo inválido ou incompatível com --vigiar")
    raiz = "agregado" if args.agregado else args.papel
    fontes = [(args.sessao or arquivo_atual(), raiz, False)]
    fontes.extend((a, "worker", True) for a in args.agente)
    fontes.extend((a, "worker", False) for a in args.worker)
    fontes.extend((a, "revisor", False) for a in args.revisor)
    sessoes = [Sessao(args.inicio, args.fim, papel, exige) for _, papel, exige in fontes]
    anterior = None
    emitidos = {}
    while True:
        for sessao, (arquivo, _, _) in zip(sessoes, fontes):
            sessao.ler(arquivo)
        resumo = resumir(sessoes, args.fim or datetime.now(timezone.utc), emitidos,
                         args.sem_telemetria)
        if args.exportar:
            print(json.dumps(exportar(resumo)))
            return
        saida = orientar(resumo, args.orcamento, args.compacto)
        avisos = [a for a in resumo["avisos"] if a not in AVISOS.values()]
        estado = (resumo["modo"], avisos,
                  [(k, v["reinicio"], faixa(v["saldo"])) for k, v in resumo["janelas"].items()])
        if estado != anterior or resumo["alerta"]:
            print(json.dumps(saida, ensure_ascii=False), flush=True)
            anterior = estado
        if not args.vigiar or (resumo["modo"] == "alerta" and not args.continuo):
            return
        time.sleep(30)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, OverflowError):
        sys.exit("Medição indisponível. Confira os arquivos, o formato e os contadores.")

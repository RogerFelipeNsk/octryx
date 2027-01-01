"""Cenários locais sem clientes, credenciais ou históricos reais."""
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import consumo  # noqa: E402


def evento(n, entrada, cache, saida, saldo=70):
    contagem = dict(input_tokens=entrada, cached_input_tokens=cache,
                    output_tokens=saida)
    janela = dict(used_percent=100 - saldo, window_minutes=300)
    return dict(type="event_msg", timestamp=f"2026-01-01T00:00:{n:02d}Z", payload=dict(
        type="token_count", rate_limits=dict(primary=janela, secondary=janela),
        info=dict(total_token_usage=contagem, model_context_window=100000,
                  last_token_usage=dict(input_tokens=entrada, total_tokens=entrada+saida))))


def meta(chave, pai=None):
    origem = dict(subagent=dict(thread_spawn=dict(parent_thread_id=pai))) if pai else "cli"
    return dict(type="session_meta", payload=dict(id=chave, source=origem))


def gravar(arquivo, *eventos):
    with arquivo.open("a", encoding="utf-8") as f:
        for registro in eventos:
            print(json.dumps(registro), file=f)


class Medicao(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.arquivo = Path(tmp.name) / "privado.jsonl"
        self.filho = Path(tmp.name) / "filho.jsonl"
        gravar(self.arquivo, meta("privado"), evento(1, 100, 80, 12),
               evento(2, 300, 130, 32), evento(3, 350, 150, 40))

    def executar(self, *args, sucesso=True):
        result = subprocess.run([sys.executable, "-B", str(SCRIPTS / "consumo.py"),
                                 "onda", "--sessao", str(self.arquivo), *args],
                                capture_output=True, text=True, timeout=5, env={})
        self.assertEqual(result.returncode == 0, sucesso, result.stderr)
        self.assertNotIn("privado", result.stdout + result.stderr)
        return json.loads(result.stdout) if sucesso else None

    def test_resumo_curto_e_limites_por_intervalo(self):
        curto = self.executar("--compacto", "--orcamento", "300")
        self.assertEqual(curto["por_papel"], {"lead": 240})
        self.assertEqual(curto["orcamento"], dict(limite=300, restante=60, estado="atencao"))
        self.assertNotIn("sessoes", curto)
        self.assertLess(len(json.dumps(curto)), len(json.dumps(self.executar())))
        self.assertEqual(self.executar("--orcamento", "301")["orcamento"]["estado"], "normal")
        r = self.executar("--compacto", "--inicio", "2026-01-01T00:00:03Z", "--orcamento", "38")
        self.assertEqual(r["volume"], 38)
        self.assertEqual(r["orcamento"]["estado"], "atingido")
        self.assertEqual(r["orcamento"]["restante"], 0)
        for args in [("--orcamento", "0"), ("--orcamento", "-1"), ("--exportar", "--compacto")]:
            self.executar(*args, sucesso=False)

    def test_orcamento_parcial_nao_atribui_zero_ao_agente(self):
        r = self.executar("--compacto", "--orcamento", "500", "--sem-telemetria", "worker", "local")
        self.assertEqual(r["por_papel"], {"lead": 240, "worker": None})
        self.assertIsNone(r["volume"])
        self.assertIsNone(r["orcamento"]["restante"])
        self.assertEqual(r["orcamento"]["estado"], "indisponivel")
        self.assertTrue(r["avisos"])

    def test_exportacao_e_grupos(self):
        uso = self.executar("--exportar")
        self.assertEqual(uso["tokens"], dict(input=350, cached=150, output=40))
        self.executar("--exportar", "--agregado", sucesso=False)
        r = dict(run_id="r", session_id="a", function="qa", client="kiro", usage=uso,
                 traffic=dict(channels=dict(a=dict(empty_waits=2)), repeated_bodies=1),
                 attempts=2, rework=1, active_ms=90, state_durations_ms=dict(busy=90))
        m = consumo.metricas([r, dict(r, session_id="b", usage=None)])
        self.assertFalse(m["completa"])
        self.assertEqual(consumo.metricas([r], 2)["volume_por_aceita"], 120)
        self.assertIsNone(consumo.metricas([r], 0)["volume_por_aceita"])
        self.assertIsNone(consumo.metricas([r, dict(r, session_id="b", usage=None)], 1)["volume_por_aceita"])
        with self.assertRaises(ValueError):
            consumo.metricas([r], -1)
        self.assertEqual(m["grupos"][0]["entrada_sem_cache"], 200)
        self.assertEqual(m["grupos"][0]["esperas_vazias"], 4)
        with self.assertRaises(ValueError):
            consumo.metricas([r, r])

    def test_intervalo_e_grupo(self):
        gravar(self.filho, meta("filho", "privado"), evento(2, 24000, 23000, 50))
        r = self.executar("--inicio", "2026-01-01T00:00:02Z", "--fim",
                          "2026-01-01T00:00:02.500Z", "--agente", str(self.filho))
        self.assertEqual(r["volume"], 1220)
        self.assertEqual(r["sessoes"][0]["tokens"]["cache"], 50)
        self.assertIn("contexto inicial", str(r["avisos"]))

    def test_nao_duplica_ou_mistura_sessoes(self):
        gravar(self.filho, meta("filho", "outra"), evento(2, 10, 0, 2))
        self.executar("--agente", str(self.filho), sucesso=False)
        self.executar("--agente", str(self.arquivo), sucesso=False)
        self.executar("--agregado", "--agente", str(self.filho), sucesso=False)
        self.assertEqual(self.executar("--agregado")["volume"], 240)
        self.assertEqual(self.executar("--agregado", "--compacto")["por_papel"], {"agregado": 240})

    def test_papeis_e_tentativas(self):
        outra = self.filho.with_name("segunda.jsonl")
        worker = self.filho.with_name("worker.jsonl")
        gravar(worker, meta("worker"), evento(1, 7, 4, 1))
        gravar(self.filho, meta("r1", "privado"), evento(1, 10, 3, 1))
        gravar(outra, meta("r2"), evento(1, 15, 5, 2))
        r = self.executar("--worker", worker, "--revisor", self.filho, "--revisor", outra)
        self.assertEqual(r["volume"], 264)
        self.assertEqual(r["volume_por_papel"], dict(lead=240, worker=4, revisor=20))
        self.assertEqual(r["cobertura"]["codex"], dict(informadas=4, medidas=4))
        self.assertEqual([p["tentativa"] for p in r["sessoes"][2:]], [1, 2])
        self.assertEqual(r["sessoes"][2]["origem"], "token_count.info.total_token_usage")
        self.assertEqual(self.executar("--papel", "revisor")["volume_por_papel"]["revisor"], 240)
        self.executar("--agente", worker, sucesso=False)
        self.executar("--agregado", "--revisor", outra, sucesso=False)
        self.executar("--revisor", outra, "--worker", outra, sucesso=False)
        self.assertIsNone(self.executar("--agregado")["volume_por_papel"]["lead"])

    def test_cobertura_parcial(self):
        parcial = evento(1, 10, 3, 1)
        del parcial["payload"]["info"]["total_token_usage"]["cached_input_tokens"]
        gravar(self.filho, meta("r1"), parcial)
        r = self.executar("--revisor", self.filho, "--sem-telemetria", "worker", "claude")
        self.assertIsNone(r["volume"])
        self.assertEqual(r["volume_por_papel"], dict(lead=240, worker=None, revisor=None))
        self.assertEqual(r["cobertura"]["codex"], dict(informadas=2, medidas=1))
        self.assertEqual(r["cobertura"]["claude"], dict(informadas=1, medidas=0))
        self.assertEqual(r["sessoes"][1]["origem"], "indisponivel")

    def test_faixas(self):
        for saldo, modo, limite in [(31, "normal", 2), (30, "economia", 1),
                                    (21, "economia", 1), (20, "retomada", 0),
                                    (11, "retomada", 0), (10, "alerta", 0), (0, "alerta", 0)]:
            janelas = dict(primary=dict(saldo=98), secondary=dict(saldo=saldo))
            self.assertEqual(consumo.decidir(janelas), (modo, limite))
        self.assertEqual(consumo.decidir({}), ("indisponivel", 1))

    def test_prioridade_oscilacao_e_reinicio_independente(self):
        emitidos = {}
        janelas = dict(primary=dict(saldo=30, reinicio=10), secondary=dict(saldo=10, reinicio=20))
        self.assertEqual(consumo.alertar(janelas, emitidos), dict(faixa=10, janelas=["secondary"]))
        self.assertIsNone(consumo.alertar({}, emitidos))
        self.assertIsNone(consumo.alertar(janelas, emitidos))
        janelas["secondary"]["saldo"] = 20
        self.assertIsNone(consumo.alertar(janelas, emitidos))
        janelas["primary"]["reinicio"] = 30
        self.assertEqual(consumo.alertar(janelas, emitidos), dict(faixa=30, janelas=["primary"]))

    def test_monitor_continuo(self):
        saldos = iter([30, 30, 21, 20, 20, 11, 10, 10, 31, 20, 10])

        def atualizar(_):
            saldo = next(saldos, None)
            if saldo is None:
                raise KeyboardInterrupt
            gravar(self.arquivo, evento(4, 350, 150, 40, saldo))

        args = ["consumo.py", "onda", "--sessao", str(self.arquivo), "--vigiar", "--continuo"]
        with patch.object(sys, "argv", args), patch.object(sys, "stdout", io.StringIO()) as saida, \
                patch.object(consumo.time, "sleep", atualizar), self.assertRaises(KeyboardInterrupt):
            consumo.main()
        leituras = [json.loads(l) for l in saida.getvalue().splitlines()]
        self.assertEqual([r["modo"] for r in leituras],
                         ["normal", "economia", "retomada", "alerta", "normal", "retomada", "alerta"])
        self.assertEqual([r["alerta"]["faixa"] for r in leituras if r["alerta"]], [30, 20, 10])

    def test_ausencia_e_reinicio(self):
        self.arquivo.write_text(json.dumps(meta("privado")) + "\n")
        dados = self.executar()
        self.assertIsNone(dados["volume"])
        self.assertEqual(dados["modo"], "indisponivel")
        gravar(self.arquivo, evento(1, 300, 0, 50), evento(2, 20, 5, 5))
        self.assertIsNone(self.executar()["volume"])

    def test_monitor_e_privacidade(self):
        gravar(self.arquivo, dict(type="response_item", timestamp="2026-01-01T00:00:02Z",
                                  payload=dict(type="function_call_output", output="privado")),
               evento(4, 78000, 300, 50, 10))
        r = self.executar("--vigiar")
        self.assertEqual(r["modo"], "alerta")
        self.assertEqual(r["sessoes"][0]["caracteres"], 7)
        self.assertIn("retomada", str(r["avisos"]))

    def test_incremental_e_escrita_parcial(self):
        s = consumo.Sessao(None, None)
        linha = json.dumps(evento(4, 600, 300, 60))
        with self.arquivo.open("a") as f:
            f.write(linha[:18])
        s.ler(self.arquivo)
        self.assertEqual(s.amostras, 3)
        with self.arquivo.open("a") as f:
            f.write(linha[18:] + "\n")
        s.ler(self.arquivo)
        s.ler(self.arquivo)
        self.assertEqual(s.amostras, 4)
        self.assertEqual(s.resumo()["tokens"]["volume"], 360)

    def test_janela_expirada_e_erro_sem_conteudo(self):
        self.assertEqual(consumo.limites(dict(rate_limits=dict(
            primary=dict(used_percent=100, resets_at=5))), 6), {})
        gravar(self.arquivo, evento(4, 400, 401, 40))
        self.executar(sucesso=False)


class Piloto(unittest.TestCase):
    def setUp(self):
        self.pares = [dict(par=i, comparavel=True,
                           referencia=dict(volume=200, aceites=2, segundos_ativos=200),
                           piloto=dict(volume=70, aceites=1, segundos_ativos=120,
                                       checks_ok=True, retrabalho_contexto=False))
                      for i in range(1, 4)]

    def test_mediana_por_entrega(self):
        self.pares[0]["piloto"]["volume"] = 300
        r = consumo.avaliar(self.pares)
        self.assertEqual(r["estado"], "aprovado")
        self.assertEqual(r["economia_mediana"], 30)
        self.assertEqual(r["tempo_mediano"], 20)
        self.assertEqual(r["economias"][0], -200)

    def test_inconclusivo(self):
        self.assertEqual(consumo.avaliar(self.pares[:2])["estado"], "inconclusivo")
        self.pares[0]["referencia"]["volume"] = 0
        self.assertEqual(consumo.avaliar(self.pares)["estado"], "inconclusivo")
        with self.assertRaises(ValueError):
            consumo.avaliar(self.pares * 2)

    def test_qualidade_tempo_retrabalho_e_volume(self):
        for campo, valor in (("checks_ok", False), ("retrabalho_contexto", True),
                             ("volume", 71), ("segundos_ativos", 121)):
            pares = json.loads(json.dumps(self.pares))
            for par in pares:
                par["piloto"][campo] = valor
            self.assertEqual(consumo.avaliar(pares)["estado"], "revisar")

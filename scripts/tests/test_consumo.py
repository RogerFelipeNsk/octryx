"""Cenários locais sem clientes, credenciais ou históricos reais."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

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

    def test_faixas(self):
        for saldo, limite in [(31, 2), (30, 1), (11, 1), (10, 0), (0, 0)]:
            janelas = dict(primary=dict(saldo=98), secondary=dict(saldo=saldo))
            self.assertEqual(consumo.decidir(janelas)[1], limite)
        self.assertEqual(consumo.decidir({}), ("indisponivel", 1))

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

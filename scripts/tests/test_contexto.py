import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from contexto import Indice


class Contexto(unittest.TestCase):
    def test_invalid_budget_reports_guidance(self):
        script = Path(__file__).resolve().parents[1] / "contexto.py"
        with tempfile.TemporaryDirectory() as root:
            Path(root, "README.md").write_text("# Guia")
            result = subprocess.run(
                [sys.executable, script, "--raiz", root, "--fonte", "README.md",
                 "--teto", "0", "guia"],
                capture_output=True, text=True,
            )
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stderr.strip(), "Confira a worktree, as fontes e a consulta.")

    def test_worktrees(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = Path(d, "a"), Path(d, "b")

            def git(*cmd):
                subprocess.run(
                    [
                        "git",
                        "-c",
                        "user.name=test",
                        "-c",
                        "user.email=test@example.com",
                        *cmd,
                    ],
                    check=True,
                    capture_output=True,
                )

            git("init", "-q", a)
            doc = a / "README.md"
            doc.write_text("# Uso\nTeste validação\n# Validação\nLocal")
            git("-C", a, "add", "README.md")
            git("-C", a, "commit", "-qm", "base")
            git("-C", a, "worktree", "add", "--detach", b, "HEAD")
            x, y = (Indice(p, ["README.md"]) for p in (a, b))
            self.assertEqual(x.buscar("validacao")["resultados"][0]["linha"], 3)
            self.assertEqual(x.buscar("validação")["caracteres"], 0)
            self.assertGreater(x.buscar("validação", repetir=True)["caracteres"], 0)
            doc.write_text("# Exclusivo\nSomente em A")
            self.assertEqual(x.buscar("exclusivo")["reindexados"], 1)
            self.assertEqual(y.buscar("exclusivo")["resultados"], [])
            self.assertEqual(x.buscar("validacao")["resultados"], [])
            doc.unlink()
            self.assertFalse(x.buscar("exclusivo")["resultados"])

    def test_limite_e_links(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d)
            (p / "a.md").write_text("alvo longo")
            (p / "link.md").symlink_to(p / "a.md")
            (p / "dir").symlink_to(p)
            i = Indice(p, ["a.md", "../a.md", "link.md", "dir/a.md", ".env"])
            r = i.buscar("alvo", 3)
            self.assertEqual(r["indisponiveis"], 4)
            self.assertEqual(r["caracteres"], 3)
            self.assertTrue(r["resultados"][0]["truncado"])
            self.assertEqual(i.buscar("alvo")["caracteres"], 10)
            self.assertEqual(i.buscar("alvo")["reindexados"], 0)

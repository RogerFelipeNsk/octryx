import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


class Resumo(unittest.TestCase):
    def test_log_privado_retorno_e_contagem(self):
        with tempfile.TemporaryDirectory() as tmp:
            pasta = Path(tmp) / "scripts"
            pasta.mkdir()
            script = Path(__file__).resolve().parents[1] / "check-resumido.sh"
            shutil.copy(script, pasta)
            check = pasta / "check.sh"
            check.write_text("""#!/bin/sh
echo 'Ran 10 tests in 1s'
echo 'test result: ok. 7 passed; 0 failed; 1 ignored;'
echo 'error: texto-privado' >&2
exit 9
""")
            check.chmod(0o700)
            resultado = subprocess.run(
                [str(pasta / script.name)], env={"TMPDIR": tmp, "PATH": "/usr/bin:/bin"},
                capture_output=True, text=True, timeout=5)
            self.assertEqual(resultado.returncode, 9)
            self.assertNotIn("texto-privado", resultado.stdout + resultado.stderr)
            self.assertIn("executados=10", resultado.stdout)
            self.assertIn("passaram=7 falharam=0 ignorados=1", resultado.stdout)
            self.assertIn("linha 3", resultado.stdout)
            log, = Path(tmp).glob("octryx-check.*")
            self.assertEqual(os.stat(log).st_mode & 0o777, 0o600)
            self.assertIn("texto-privado", log.read_text())

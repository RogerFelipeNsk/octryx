"""Piloto descartável da 0.9. Use --tokens para medir a resposta com tiktoken."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
BIN = Path(os.environ.get("OCTRYX_TEST_CLI", ROOT / "target/debug/octryx")).resolve()


def pilot(encoding=None):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        a, b = root / "a", root / "b"
        env = dict(PATH=os.environ["PATH"], HOME=str(root), GIT_CONFIG_NOSYSTEM="1")

        def cli(repo, *args, ok=True):
            res = subprocess.run(
                [BIN, *args],
                cwd=repo,
                env=env,
                capture_output=True,
                text=True,
                timeout=15,
            )
            if (res.returncode == 0) != ok:
                raise RuntimeError(args, res.stderr[:200])
            return res.stdout

        def git(*args):
            subprocess.run(
                [
                    "git",
                    "-c",
                    "user.email=pilot@example.com",
                    "-c",
                    "user.name=pilot",
                    *args,
                ],
                env=env,
                check=True,
                capture_output=True,
            )

        git("init", "-q", a)
        (a / "README.md").write_text("Legado")
        cmd = ["--json", "preparar", "--somente", "projeto"]
        assert json.loads(cli(a, *cmd, ok=False))["bloqueado"]
        (a / "AGENTS.md").write_text("Mantenha a mudança dentro do componente autorizado.")
        proposta = cmd + ["--validacao", "touch jamais"]
        cli(a, *proposta, ok=False)
        assert not (a / "octryx-playbook.md").exists()
        assert not json.loads(cli(a, *proposta, "--aplicar"))["bloqueado"]
        assert not (a / "jamais").exists()
        cli(a, *proposta, "--aplicar", ok=False)
        print(
            "Legado · lacuna, prévia, aplicação sem execução, revalidação e recusa de sobrescrita"
        )
        # Mesmas fontes e funções nas duas worktrees, sem copiar nenhum segredo.
        fontes = {
            "lead": (
                "plano.md",
                "indexação continuidade",
                "docs/esteira/05-conhecimento-e-contexto.md",
            ),
            "worker": ("prepare.rs", "proposal", "crates/octryx-cli/src/prepare.rs"),
            "review": (
                "controle.md",
                "proteção recuperação",
                "docs/esteira/08-seguranca-e-privacidade.md",
            ),
        }

        def config(role, source):
            return f'[functions.{role}]\nprofile="claude"\nallow=["project.read"]\nread=["{source}"]\n'

        conf = ""
        for role, (source, _, origin) in fontes.items():
            (a / source).write_bytes((ROOT / origin).read_bytes())
            conf += config(role, source)
        (a / "octryx.toml").write_text(conf)
        git("-C", a, "add", ".")
        git("-C", a, "commit", "-qm", "base")
        git("-C", a, "worktree", "add", "--detach", b, "HEAD")
        (b / "plano.md").write_text(
            (b / "plano.md").read_text()
            + "\n## Exclusivo B\nSomente na segunda pasta.\n"
        )
        for repo in [a, b]:
            for role, (source, query, _) in fontes.items():
                args = ["contexto", "--funcao", role, "--fonte", source]
                data = cli(repo, *args, query, query)
                first, second = map(json.loads, data.splitlines())
                assert first["resultados"][0]["fonte"] == source
                assert not second["caracteres"] and not second["reindexados"]
                if encoding:
                    count = lambda s: len(encoding.encode_ordinary(s))
                    print(
                        repo.name,
                        role,
                        count((repo / source).read_text()),
                        count(data.splitlines()[0]),
                        count(data.splitlines()[1]),
                    )
            assert bool(
                json.loads(cli(repo, "contexto", "--fonte", "plano.md", "exclusivo"))[
                    "resultados"
                ]
            ) == (repo == b)
            cli(
                repo,
                "contexto",
                "--funcao",
                "lead",
                "--fonte",
                "controle.md",
                "recuperação",
                ok=False,
            )
            cap = cli(
                repo,
                "contexto",
                "--fonte",
                "plano.md",
                "--teto",
                "10",
                "continuidade",
                "continuidade",
            )
            assert json.loads(cap.splitlines()[1])["estado"] == "limite_atingido"
        (a / "octryx.toml").write_text(conf.replace("project.read", "snapshot.read"))
        denied = cli(
            a,
            "contexto",
            "--funcao",
            "lead",
            "--fonte",
            "plano.md",
            "continuidade",
            ok=False,
        )
        assert not denied
        (b / "octryx.toml").write_text(config("lead", "controle.md"))
        cli(
            b,
            "contexto",
            "--funcao",
            "lead",
            "--fonte",
            "plano.md",
            "exclusivo",
            ok=False,
        )
        print(
            "Duas worktrees · três funções, referências, escopo, revogação, deduplicação e teto"
        )


if __name__ == "__main__":
    enc = None
    if "--tokens" in sys.argv:
        import tiktoken

        enc = tiktoken.get_encoding("o200k_base")
    pilot(enc)

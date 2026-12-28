"""Offline checks for published Markdown and release examples."""

import re
import subprocess
import unittest
from pathlib import Path
from urllib.parse import unquote, urlsplit


ROOT = Path(__file__).resolve().parents[2]


def read(path):
    return (ROOT / path).read_text(encoding="utf-8")


def headings(text):
    titles = re.findall(r"^#{1,6} +(.+)$", text, re.MULTILINE)
    return {re.sub(r"[^\w -]", "", title.lower()).replace(" ", "-") for title in titles}


class Documentation(unittest.TestCase):
    def test_release_references(self):
        package = read("Cargo.toml").split("[workspace.package]", 1)[1].split("\n[", 1)[0]
        version = re.search(r'^version\s*=\s*"([^"]+)"', package, re.MULTILINE)[1]
        releases = re.findall(r"^## \[([\d.]+)\] - ", read("CHANGELOG.md"), re.MULTILINE)
        # As referências de instalação apontam para a versão estável durante um ensaio RC.
        if "-" not in version:
            self.assertEqual(releases[0], version)
        version = releases[0]
        references = {
            "README.md": [f"OCTRYX_VERSION={version}`"],
            "SECURITY.md": [f"[{version} release]", f"/releases/tag/v{version})"],
            "docs/architecture.md": [f"Referência da v{version} "],
            "docs/releasing.md": [f"tag=v{version}\n", f"versão {version}."],
            "CHANGELOG.md": [f"/compare/v{version}...HEAD", f"[{version}]: "],
        }
        for filename, expected in references.items():
            for reference in expected:
                with self.subTest(filename=filename, reference=reference):
                    self.assertIn(reference, read(filename), f"Update {filename} for {version}")

    def test_local_markdown_links(self):
        files = subprocess.check_output(
            ["git", "ls-files", "-z"], cwd=ROOT, text=True
        ).split("\0")
        tracked = {Path(name) for name in files if name}
        targets = tracked | {parent for path in tracked for parent in path.parents}
        for doc in sorted(tracked):
            if doc.suffix != ".md":
                continue
            prose = re.sub(r"^```.*?^``` *$", "", read(doc), flags=re.M | re.S)
            for href in re.findall(r"\]\(([^\s)]+)\)", prose):
                link = urlsplit(href)
                if link.scheme or link.netloc:
                    continue
                with self.subTest(doc=str(doc), link=href):
                    path = doc.parent / unquote(link.path) if link.path else doc
                    path = (ROOT / path).resolve().relative_to(ROOT)
                    self.assertIn(path, targets, f"Untracked link target in {doc}: {href}")
                    if link.fragment and path.suffix == ".md":
                        self.assertIn(unquote(link.fragment), headings(read(path)))

"""Verificações de publicação em um repositório temporário sem acesso remoto."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]


class Sensitive(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.env = {
            "HOME": directory.name,
            "PATH": os.environ["PATH"],
            "GIT_CONFIG_NOSYSTEM": "1",
        }
        self.git("init", "-q")
        (self.root / "scripts").mkdir()
        for path in (".gitignore", "scripts/check-sensitive.sh", "scripts/check_sensitive.py"):
            shutil.copy(ROOT / path, self.root / path)
        self.git("add", ".gitignore")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.root, env=self.env, check=True,
                       capture_output=True, timeout=10)

    def scan(self, *args, ok=False):
        result = subprocess.run(["scripts/check-sensitive.sh", *args], cwd=self.root,
                                env=self.env, capture_output=True, text=True, timeout=15)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0 if ok else 1, output)
        return output

    def test_index_and_local_file_may_differ(self):
        path = self.root / "-pasta com espaço\nlinha"
        secret = "github_pat_" + "x" * 40
        path.write_text(secret)
        self.git("add", "--", path.name)
        path.write_text("public")
        for args in ((), ("--all",)):
            output = self.scan(*args)
            self.assertIn("[github_token]", output)
            self.assertNotIn(secret, output)
            self.assertNotIn(path.name, output)
        self.scan(path.name, ok=True)
        self.git("add", "--", path.name)
        path.write_text(secret)
        self.scan(ok=True)
        self.assertIn("[github_token]", self.scan(path.name))

    def test_only_ssh_clone_address_is_allowed(self):
        path = self.root / "clone.txt"
        path.write_text("git@" + "github.com:example/repo.git")
        self.git("add", path.name)
        self.scan(ok=True)
        path.write_text("contact@" + "github.com:example/repo.git")
        self.git("add", path.name)
        self.assertIn("[email]", self.scan())

    def test_private_filename_redacted(self):
        name = "github_pat_" + "x" * 32
        (self.root / name).write_text("public")
        self.git("add", name)
        output = self.scan()
        self.assertIn("[private_filename]", output)
        self.assertNotIn(name, output)

    def test_forced_add_and_unstaged_ignore_changes(self):
        paths = [
            "target/debug/octryx", "dist/octryx.tar.gz", "docs/plans/plan.md",
            "docs/reports/session.md", "spikes/probe", ".octryx/work",
            "octryx.toml", "session.jsonl", "db.sqlite-wal", ".env.local", ".codex/config.toml",
        ]
        for name in paths:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("private")
        self.git("add", "-f", "--", *paths)
        (self.root / ".gitignore").write_text("")
        self.assertEqual(self.scan("--all").count("[private_path_or_unsupported_file]"), len(paths))

    def test_desktop_icons_are_pinned_by_path_and_content(self):
        icons = self.root / "apps/desktop/src-tauri/icons"
        icons.mkdir(parents=True)
        (icons / "128x128.png").write_bytes(b"\x89PNG\r\n\x1a\n\0modified")
        (icons / "icon.icns").write_bytes(b"icns\0modified")
        (icons / "other.icns").write_bytes(b"icns\0other")
        self.git("add", "apps")
        output = self.scan()
        self.assertEqual(output.count("[modified_desktop_icon]"), 2)
        self.assertIn("[unexpected_binary]", output)

    def test_database_exception_binary_and_symlink(self):
        fixture = self.root / "crates/octryx-bus/tests/fixtures/v0_1_0_bus.db"
        fixture.parent.mkdir(parents=True)
        fixture.write_bytes(b"SQLite format 3\0")
        (self.root / "hidden").write_bytes(b"data\0data")
        (self.root / "symlink").symlink_to("missing")
        self.git("add", "crates", "hidden", "symlink")
        output = self.scan()
        self.assertIn("[modified_database]", output)
        self.assertIn("[unexpected_binary]", output)
        self.assertIn("[private_path_or_unsupported_file]", output)

    def test_credentials_and_private_paths_redacted(self):
        secret = "x" * 32
        home = "/" + "Users/" + "private"
        data = [home, "oauth_token = " + secret, "https://user:" + secret + "@example.com",
                "Bearer " + secret, "ASIA" + "X" * 16]
        (self.root / "sample").write_text("\n".join(data))
        self.git("add", "sample")
        output = self.scan()
        for label in ("home_macos", "secret_assignment", "url_credential",
                      "authorization", "aws_access_key"):
            self.assertIn(f"[{label}]", output)
        self.assertNotIn(secret, output)
        self.assertNotIn(home, output)

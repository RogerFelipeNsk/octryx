"""Verifica o conteúdo que o Git publicaria sem imprimir os valores encontrados."""

import hashlib
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile


DESKTOP_ICONS = {
    b"apps/desktop/src-tauri/icons/128x128.png": "7ecce82e3072655b8d6793f4009ff84224d6a29b70592cac80e33c970b1b268a",
    b"apps/desktop/src-tauri/icons/icon.icns": "8195415d491d66432dae2c80ad9f753783d21770d8de324ef509071351dfdb66",
}

RULES = {
    "email": rb"[A-Za-z0-9._%+-]{1,64}@[A-Za-z0-9.-]{1,253}\.[A-Za-z]{2,}",
    "home_macos": rb"/Users/[\w.-]+",
    "home_linux": rb"/home/[\w.-]+",
    "home_windows": rb"(?i)[A-Z]:\\+Users\\+[\w.-]+",
    "openai_key": rb"sk-[\w-]{20,}",
    "github_token": rb"(?:gh[pousr]_[\w]{30,}|github_pat_[\w]{20,})",
    "google_api_key": rb"AIza[\w-]{30,}",
    "aws_access_key": rb"(?:AKIA|ASIA)[0-9A-Z]{16}",
    "slack_token": rb"xox[abprs]-[\w-]{10,}",
    "private_key": rb"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----",
    "authorization": rb"(?i)(?:bearer|basic)\s+[a-z0-9._~+/=-]{20,}",
    "url_credential": rb"(?i)(?:https?|ssh|postgres(?:ql)?|mysql|redis)://[^\s/@:]+:(?!\{\}@|\?\*@)[^\s/@]+@",
    "secret_assignment": (
        rb"""(?i)\b(?:[a-z0-9]+_){0,6}(?:password|passwd|token|secret|api_key|access_key)"""
        rb"""["']?\s*[:=]\s*["']?[\w+/=.~-]{20,}(?![\w+/=.~(-])"""
    ),
}
PATTERNS = [(label, re.compile(pattern)) for label, pattern in RULES.items()]
EXAMPLE = re.compile(
    rb"(?:[\w.%+-]+@(?:example\.(?:com|net|org)|users\.noreply\.github\.com|anthropic\.com)"
    rb"|/(?:Users|home)/(?:\.+|example))"
)
DB_FIXTURE = "crates/octryx-bus/tests/fixtures/v0_1_0_bus.db"
DB_DIGEST = "b458b521b3d9b8082705f5989587ef9204ab02d14506de7a641c35120f3ec8d1"
MAX_BYTES = 8 * 1024 * 1024


def findings(data):
    for label, pattern in PATTERNS:
        for match in pattern.finditer(data):
            # O usuário SSH fixo do GitHub em URLs de clone não identifica uma pessoa.
            if (label == "email" and match.group() == b"git@" + b"github.com"
                    and data[match.end():match.end() + 1] in (b":", b"/")):
                continue
            if not EXAMPLE.fullmatch(match.group()):
                yield label, data.count(b"\n", 0, match.start()) + 1
                break


def git(*args):
    return subprocess.check_output(["git", "--no-replace-objects", *args], stderr=subprocess.DEVNULL)


def records(*args):
    return filter(None, git(*args).split(b"\0"))


def indexed_files(all_files):
    selected = None if all_files else set(records(
        "diff", "--cached", "--no-renames", "--name-only", "-z", "--diff-filter=ACMTU"
    ))
    entries = {}
    for record in records("ls-files", "--stage", "-z"):
        header, path = record.split(b"\t", 1)
        mode, oid, stage = header.split()
        if stage != b"0":
            raise ValueError("unmerged")
        if selected is None or path in selected:
            entries[path] = (mode, oid)
    # Leia o .gitignore do índice. Uma edição não preparada não pode liberar um arquivo.
    with tempfile.NamedTemporaryFile() as rules:
        if git("ls-files", "-z", "--", ".gitignore"):
            rules.write(git("show", ":.gitignore"))
            rules.flush()
        ignored = set(records("ls-files", "-z", "--cached", "--ignored",
                              "--exclude-from=" + rules.name))
    for path, (mode, oid) in entries.items():
        if path in ignored or mode not in (b"100644", b"100755"):
            yield path, None
        elif int(git("cat-file", "-s", oid)) > MAX_BYTES:
            yield path, None
        else:
            yield path, git("cat-file", "blob", oid)


def local_files(names):
    for name in names:
        path = Path(name)
        data = None
        if (not path.is_absolute() and ".." not in path.parts
                and not any(p.is_symlink() for p in [path, *path.parents])
                and stat.S_ISREG(path.stat().st_mode) and path.stat().st_size <= MAX_BYTES
                and subprocess.run(["git", "check-ignore", "-q", "--no-index", "--", path],
                                   stderr=subprocess.DEVNULL).returncode == 1):
            data = path.read_bytes()
        yield os.fsencode(path), data


def check(path, data):
    if data is None:
        yield "private_path_or_unsupported_file", 0
    elif path in DESKTOP_ICONS:
        if hashlib.sha256(data).hexdigest() != DESKTOP_ICONS[path]:
            yield "modified_desktop_icon", 0
    elif os.fsdecode(path) == DB_FIXTURE:
        if hashlib.sha256(data).hexdigest() != DB_DIGEST:
            yield "modified_database", 0
    elif b"\0" in data:
        if not (path.startswith(b"assets/") and path.endswith(b".png")
                and data.startswith(b"\x89PNG\r\n\x1a\n")):
            yield "unexpected_binary", 0
    else:
        yield from findings(data)


def main(args):
    if args == ["--all"] or not args:
        mode = "all" if args else "staged"
        files = indexed_files(bool(args))
    else:
        mode = "args"
        files = local_files(args)
    total = 0
    found = False
    for path, data in files:
        total += 1
        # Evite sequências de controle, comandos do Actions e segredos no nome.
        if any(findings(path)):
            print("SENSITIVE  <nome omitido> [private_filename]")
            found = True
            continue
        label = ascii(os.fsdecode(path))
        for rule, line in check(path, data):
            print(f"SENSITIVE  {label}:{line} [{rule}]")
            found = True
    if found:
        print("Verifique os arquivos indicados antes de publicar.")
        return 1
    print(f"check-sensitive: ok ({total} arquivo(s), modo {mode})")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except (OSError, ValueError, subprocess.CalledProcessError):
        sys.exit("Varredura incompleta. Verifique o índice Git e os arquivos informados.")

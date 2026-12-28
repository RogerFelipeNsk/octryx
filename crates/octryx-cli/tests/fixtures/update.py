"""Offline release server, attestation client and disposable installation."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

binary, current = sys.argv[1:]
future = "99.0.0"
linux = sys.platform.startswith("linux")
bins = ["octryxd"] + (["octryx-sandbox"] if linux else []) + ["octryx"]
marker = ".octryx-release"


def executable(path, script):
    path.write_text(script)
    path.chmod(0o755)


def invoke(*args, failure=None, **options):
    result = subprocess.run(
        [cli, "--data-dir", data, *args], cwd=root, timeout=25,
        env=dict(os.environ, PATH=f"{root}:" + os.environ["PATH"],
                 TAG=future, **options), text=True, capture_output=True)
    if failure:
        assert result.returncode and failure in result.stderr, result
    else:
        assert result.returncode == 0, result
    return result.stdout


def fixture(folder, tag):
    for name in bins:
        executable(folder / name, f"#!/bin/sh\necho {name} {tag}\n")
    executable(folder / "octryxd", f"""#!/usr/bin/env python3
import json, os, socket, sys
if sys.argv[1] == "--version":
    print("octryxd {tag}")
    sys.exit()
if os.getenv("FAIL_START"):
    sys.exit(1)
s = socket.socket(socket.AF_UNIX)
s.bind(sys.argv[2]+"/octryxd.sock")
s.listen()
c, _ = s.accept()
msg = json.loads(c.makefile().readline())
ping = dict(version="{tag}", pid=os.getpid(), uptime_ms=1, data_dir=sys.argv[2])
c.sendall((json.dumps(dict(jsonrpc="2.0", id=msg["id"], result=ping))+"\\n").encode())
""")
    (folder / marker).write_text(tag)


def fingerprint():
    return [(root / name).read_bytes() for name in bins + [marker]]


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    data = root / "data"
    data.mkdir()
    (data / "sentinel").write_text("keep")
    cli = root / "octryx"
    fixture(root, current)
    shutil.copy2(binary, cli)
    before = fingerprint()
    executable(root / "curl", """#!/bin/sh
case "$MODE" in
    offline) exit 6 ;;
    same) TAG="$CURRENT" ;;
esac
while [ "$#" -gt 0 ]; do
    case "$1" in
        -fsSLI) echo "https://github.com/RogerFelipeNsk/octryx/releases/tag/v$TAG"; exit ;;
        --output) shift; out=$1 ;;
        --) shift; break ;;
    esac
    shift
done
case "$MODE" in
    full) echo 'No space left on device' >&2; exit 23 ;;
    bad) echo damaged > "$out"; exit ;;
esac
cp "${1##*/}" "$out"
""")
    executable(root / "gh", """#!/bin/sh
case "$*" in
  "attestation verify "*"--repo RogerFelipeNsk/octryx --signer-workflow RogerFelipeNsk/octryx/.github/workflows/release.yml --source-ref refs/tags/v$TAG")
    test "$MODE" != denied ;;
  *) exit 1 ;;
esac
""")
    info = json.loads(invoke("update", "--check", "--json"))
    assert info["available"] and info["origin"] == "release" and info["writable"]
    invoke("update", MODE="same", CURRENT=current)
    invoke("update", MODE="offline", failure="rede")
    for path, reason in [(root / ".octryx-update.lock", "outra atualização"),
                         (data / "octryxd.lock", "daemon ativo mesmo sem sessões")]:
        with path.open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            if path.name == "octryxd.lock":
                assert json.loads(invoke("update", "--check", "--json"))["daemon_lock"] is True
            invoke("update", failure=reason)
    with (root / "octryxd").open("rb") as daemon:
        fcntl.flock(daemon, fcntl.LOCK_SH)
        assert json.loads(invoke("update", "--check", "--json"))["binary_lock"] is True
        invoke("update", failure="daemon ativo nesta instalação")
    package = root / f"octryx-v{future}-{info['target']}"
    package.mkdir()
    fixture(package, future)
    archive = root / (package.name + ".tar.gz")
    with tarfile.open(archive, "w:gz") as tar:
        tar.add(package, arcname=package.name)
    checksum = root / (archive.name + ".sha256")
    checksum.write_text(hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name)
    invoke("update", MODE="full", failure="No space")
    invoke("update", MODE="bad", failure="hash")
    invoke("update", MODE="denied", failure="atestação")
    invoke("update", FAIL_START="1", failure="conjunto anterior restaurado")
    assert fingerprint() == before
    invoke("update")
    assert all((root / name).read_bytes() == (package / name).read_bytes() for name in bins)
    backup = root / ".octryx-backup"
    assert [(backup / name).read_bytes() for name in bins + [marker]] == before
    # Simula o primeiro arranque da CLI real com uma versão anterior guardada.
    cli.unlink()
    shutil.copy2(binary, cli)
    (root / marker).write_text(current)
    invoke("rollback", MODE="offline")
    assert fingerprint() == before
    (backup / "octryxd").write_text("damaged")
    invoke("rollback", failure="backup alterado")
    assert fingerprint() == before and (data / "sentinel").read_text() == "keep"

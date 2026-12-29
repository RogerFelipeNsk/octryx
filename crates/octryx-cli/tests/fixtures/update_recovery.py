"""Real daemon, isolated sockets and same-inode interrupted update."""
import fcntl
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

binary = Path(sys.argv[1])
version = sys.argv[2]

with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    root = Path(tmp)
    cli = root / "octryx"
    daemon = root / "octryxd"
    shutil.copy2(binary, cli)
    shutil.copy2(binary.with_name("octryxd"), daemon)
    marker = root / ".octryx-release"
    marker.write_text(version)
    files = [daemon]
    if sys.platform.startswith("linux"):
        sandbox = root / "octryx-sandbox"
        sandbox.write_text("#!/bin/sh\nexit 0\n")
        sandbox.chmod(0o755)
        files.append(sandbox)
    files.extend([cli, marker])
    alias = root / "links" / "octryxd"
    alias.parent.mkdir()
    alias.symlink_to(daemon)
    start = [alias, "--data-dir", root / "one"]
    rollback = [cli, "--data-dir", root / "two", "rollback"]

    def rejected(args, reason):
        result = subprocess.run(args, capture_output=True, text=True, timeout=60)
        assert result.returncode and reason in result.stderr, result

    child = subprocess.Popen(start, stdout=subprocess.DEVNULL)
    try:
        for _ in range(200):
            if (root / "one/octryxd.sock").exists():
                break
            time.sleep(0.05)
        else:
            raise AssertionError("daemon indisponível")
        rejected(rollback, "daemon ativo nesta instalação")
        assert child.poll() is None
    finally:
        child.terminate()
        child.wait(timeout=10)

    with daemon.open("rb") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        rejected(start, "atualização do Octryx em andamento")

    pending = root / ".octryx-pending"
    pending.mkdir()
    for file in files:
        os.link(file, pending / file.name)
    digest = "".join(hashlib.sha256(file.read_bytes()).hexdigest() for file in files)
    (pending / "hashes").write_text(digest)
    rejected(start, "troca pendente")
    rejected([cli, "update"], "troca interrompida")
    marker.unlink()
    marker.write_text("0.0.1")
    subprocess.run(rollback, check=True, timeout=40)
    assert not pending.exists() and marker.read_text() == version

    # Um backup com inodes distintos deve passar pelo health com o daemon real.
    backup = root / ".octryx-backup"
    backup.mkdir()
    for file in files:
        shutil.copy2(file, backup / file.name)
    (backup / "hashes").write_text(digest)
    previous = daemon.stat().st_ino
    child = subprocess.Popen([daemon, "--data-dir", root / "two"], stdout=subprocess.DEVNULL)
    try:
        for _ in range(200):
            if (root / "two/octryxd.sock").exists():
                break
            time.sleep(0.05)
        else:
            raise AssertionError("daemon ocioso indisponível")
        (backup / "hashes").write_text("bad")
        rejected(rollback, "backup alterado")
        assert child.poll() is None and (root / "two/octryxd.sock").exists()
        (backup / "hashes").write_text(digest)
        subprocess.run(rollback, check=True, timeout=60)
        assert child.wait(timeout=10) == 0
    finally:
        if child.poll() is None:
            child.terminate()
            child.wait(timeout=10)
    assert daemon.stat().st_ino != previous

    # O daemon falso impede a última renomeação da restauração neste diretório.
    broken = backup / "octryxd"
    broken.write_text("""#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
test -d .octryx-pending
mv .octryx-release saved-marker
mkdir .octryx-release
exit 1
""")
    digest = "".join(hashlib.sha256((backup / f.name).read_bytes()).hexdigest() for f in files)
    (backup / "hashes").write_text(digest)
    rejected(rollback, "restauração incompleta")
    assert pending.exists()
    marker.rmdir()
    (root / "saved-marker").rename(marker)
    subprocess.run(rollback, check=True, timeout=40)
    assert not pending.exists()

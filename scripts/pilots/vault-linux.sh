#!/bin/sh
# Somente em um contêiner descartável com Secret Service, sem rede ou volumes pessoais.
set -eu
test -f /.dockerenv
test -x /target/debug/octryx
exec dbus-run-session -- sh -eu <<'PILOT'
export HOME=$(mktemp -d)
export XDG_RUNTIME_DIR=$HOME/runtime
mkdir -m700 "$XDG_RUNTIME_DIR"
printf disposable | gnome-keyring-daemon --unlock --components=secrets >/dev/null
cd "$HOME"
git init -q a; git init -q b
cd a
key(){ /target/debug/octryx cofre --perfil claude "$@"; }
printf synthetic | key guardar --ttl 2
key status |grep -x vigente
/target/debug/octryx cofre --perfil codex status |grep -x ausente_ou_bloqueado
(cd ../b; key status |grep -x ausente_ou_bloqueado)
if OCTRYX_SESSION_ID=agent /target/debug/octryx cofre --perfil claude status 2>/dev/null; then exit 1; fi
sleep 3
key status |grep -x expirada
printf renewed | key guardar --ttl 60
key status |grep -x vigente
key revogar
key status |grep -x ausente_ou_bloqueado
PILOT

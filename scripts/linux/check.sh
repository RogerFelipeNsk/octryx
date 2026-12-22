#!/bin/sh
# Roda scripts/check.sh (fmt, clippy, testes) num container Linux, sobre uma cópia da árvore
# de trabalho atual (inclui mudanças não commitadas, sem o target/ do host).
# Uso: scripts/linux/check.sh [comando...]   (padrão: scripts/check.sh)
# Requer docker (ou CONTAINER=podman). O cache do cargo fica em volumes nomeados.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
engine=${CONTAINER:-docker}
image=octryx-linux-check
"$engine" build -q -t "$image" "$root/scripts/linux" >/dev/null
src=$(mktemp -d "${TMPDIR:-/tmp}/octryx-linux.XXXXXX")
trap 'rm -rf "$src"' EXIT
# Arquivos rastreados e novos não ignorados, como estão no disco.
(cd "$root" && git ls-files -co --exclude-standard -z | xargs -0 tar -cf - ) | tar -xf - -C "$src"
(cd "$src" && git init -q && git add -A && git -c user.name=x -c user.email=x@example.com commit -qm snapshot)
[ "$#" -gt 0 ] || set -- scripts/check.sh
# A cópia entra só leitura e é copiada para o disco do container: o compartilhamento de pastas
# do Docker Desktop (fakeowner) não funciona com Landlock, e os testes de sandbox leem a árvore.
"$engine" run --rm --init \
    -v "$src:/octryx/host:ro" \
    -v octryx-linux-cargo:/octryx/cargo \
    -v octryx-linux-target:/octryx/target \
    -e CARGO_TARGET_DIR=/octryx/target -e CARGO_HOME=/octryx/cargo \
    -e CARGO_INCREMENTAL=0 \
    "$image" sh -c 'cp -R --preserve=mode /octryx/host/. /octryx/src && exec "$@"' sh "$@"

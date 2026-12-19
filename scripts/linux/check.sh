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
"$engine" run --rm --init \
    -v "$src:/octryx/src" \
    -v octryx-linux-cargo:/octryx/cargo \
    -v octryx-linux-target:/octryx/target \
    -e CARGO_TARGET_DIR=/octryx/target -e CARGO_HOME=/octryx/cargo \
    "$image" "$@"

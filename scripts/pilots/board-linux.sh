#!/bin/sh
# Integração com o cofre descartável, sem conexão a um board real.
set -eu
cd "$(dirname "$0")/../.."
engine=${CONTAINER:-docker}
scripts/linux/check.sh env CARGO_PROFILE_DEV_DEBUG=0 cargo build --locked -p octryx-cli
"$engine" build -q -t octryx-board-test - <<'IMAGE'
FROM octryx-linux-check
USER root
RUN apt-get update -qq && apt-get install -y --no-install-recommends dbus-x11 gnome-keyring libsecret-tools
USER octryx
IMAGE
"$engine" run --rm --network none \
    -v octryx-linux-target:/target:ro \
    -v "$PWD/connectors:/work/connectors:ro" \
    -v "$PWD/scripts/pilots:/work/scripts/pilots:ro" \
    octryx-board-test dbus-run-session -- sh -ec '
        HOME=$(mktemp -d)
        export HOME XDG_RUNTIME_DIR="$HOME/runtime" OCTRYX_DATA_DIR="$HOME/data" PATH="/target/debug:$PATH"
        mkdir -m700 "$XDG_RUNTIME_DIR"
        printf disposable | gnome-keyring-daemon --unlock --components=secrets >/dev/null
        python3 -B /work/scripts/pilots/board.py
    '

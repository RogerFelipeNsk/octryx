#!/bin/sh
# Execute na raiz do Octryx com o caminho de outro repositório Git local.
set -eu
test "$#" -eq 1 || { echo "uso: $0 OUTRO_REPOSITORIO" >&2; exit 2; }
git -C "$1" rev-parse --verify HEAD >/dev/null
test "$(git rev-parse --path-format=absolute --git-common-dir)" != "$(git -C "$1" rev-parse --path-format=absolute --git-common-dir)"
scripts/check-desktop.sh
export OCTRYX_PILOT_BIN="${CARGO_TARGET_DIR:-target}/debug"
OCTRYX_TEST_CLI="$OCTRYX_PILOT_BIN/octryx" python3 -B scripts/pilots/prepare.py
desktop="${CARGO_TARGET_DIR:-apps/desktop/src-tauri/target}/debug/octryx-desktop"
if [ "$(uname -s)" = Linux ] && [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    dbus-run-session -- xvfb-run -a python3 -B apps/desktop/tests/pilot.py "$desktop" . "$1"
else
    python3 -B apps/desktop/tests/pilot.py "$desktop" . "$1"
fi
scripts/pilots/board-linux.sh
"${CONTAINER:-docker}" run --rm --network none \
    -v octryx-linux-target:/target:ro \
    -v "$PWD/scripts/pilots/vault-linux.sh:/test:ro" octryx-board-test sh /test

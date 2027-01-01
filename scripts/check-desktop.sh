#!/bin/sh
# Testa a janela e a CLI local sem tocar na base de execuções do operador.
set -eu
cd "$(dirname "$0")/.."
cargo build --locked -p octryx-cli -p octryxd
export OCTRYX_TEST_CLI="${CARGO_TARGET_DIR:-$PWD/target}/debug/octryx"
case "$OCTRYX_TEST_CLI" in /*) ;; *) OCTRYX_TEST_CLI="$PWD/$OCTRYX_TEST_CLI" ;; esac
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
    case "$CARGO_TARGET_DIR" in /*) ;; *) export CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;; esac
fi
cd apps/desktop
npm ci
npm test
manifest=src-tauri/Cargo.toml
cargo fmt --manifest-path "$manifest" --check
cargo clippy --locked --manifest-path "$manifest" --all-targets -- -D warnings
cargo test --locked --manifest-path "$manifest"
cargo build --locked --manifest-path "$manifest"
binary="${CARGO_TARGET_DIR:-src-tauri/target}/debug/octryx-desktop"
if [ "$(uname -s)" = Linux ] && [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    dbus-run-session -- xvfb-run -a python3 smoke.py "$binary"
else
    python3 smoke.py "$binary"
fi

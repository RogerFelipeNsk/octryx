#!/bin/sh
# Uso após npm ci e npm run build. O binário fica independente da CLI.
set -eu
cd "$(dirname "$0")"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' src-tauri/Cargo.toml)
arch=$(dpkg --print-architecture)
profile=${PROFILE:-release}
case "$profile" in
  release) cargo build --locked --release --manifest-path src-tauri/Cargo.toml ;;
  debug) cargo build --locked --manifest-path src-tauri/Cargo.toml ;;
  *) exit 2 ;;
esac
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
binary=${CARGO_TARGET_DIR:-src-tauri/target}/$profile/octryx-desktop
install -Dm755 "$binary" "$stage/usr/bin/octryx-desktop"
install -Dm644 src-tauri/icons/128x128.png "$stage/usr/share/pixmaps/octryx-desktop.png"
mkdir -p "$stage/usr/share/applications" "$stage/DEBIAN" dist
cat >"$stage/usr/share/applications/octryx-desktop.desktop" <<'ENTRY'
[Desktop Entry]
Name=Octryx
Comment=Central de execução local do Octryx
Type=Application
Exec=/usr/bin/octryx-desktop
Icon=octryx-desktop
Terminal=false
Categories=Development;
ENTRY
cat >"$stage/DEBIAN/control" <<CONTROL
Package: octryx-desktop
Version: $(printf %s "$version" | sed 's/-/~/')
Architecture: $arch
Maintainer: Octryx <octryx@example.com>
Depends: libwebkit2gtk-4.1-0, libgtk-3-0, libayatana-appindicator3-1
Description: Central de execução local para o daemon octryxd
CONTROL
dpkg-deb --root-owner-group --build "$stage" "dist/octryx-desktop-$version-$arch-$profile.deb"

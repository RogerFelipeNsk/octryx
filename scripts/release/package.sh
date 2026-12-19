#!/bin/sh
# Empacota os binários de release de um alvo: dist/octryx-v<versão>-<alvo>.tar.gz e o .sha256.
# Uso: scripts/release/package.sh <alvo> [pasta-dos-binários]
#      (padrão: target/<alvo>/release; o CI e o teste do instalador usam este script)
set -eu
target=${1:?uso: package.sh <alvo> [pasta-dos-binários]}
root=$(CDPATH='' cd -- "$(dirname -- "$0")/../.." && pwd)
bindir=${2:-"$root/target/$target/release"}
version=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")
[ -n "$version" ] || { echo "versão não encontrada em Cargo.toml" >&2; exit 1; }
name="octryx-v$version-$target"
dist="$root/dist"
stage="$dist/$name"
rm -rf "$stage"
mkdir -p "$stage"
bins="octryx octryxd"
case "$target" in
    *-linux-*) bins="$bins octryx-sandbox" ;;  # lançador Landlock; o daemon o procura na mesma pasta
esac
for bin in $bins; do
    test -x "$bindir/$bin" || { echo "binário ausente: $bindir/$bin" >&2; exit 1; }
    cp "$bindir/$bin" "$stage/"
done
cp "$root/README.md" "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$stage/"
(cd "$dist" && tar -czf "$name.tar.gz" "$name")
rm -rf "$stage"
if command -v sha256sum >/dev/null 2>&1; then
    (cd "$dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
else
    (cd "$dist" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
fi
echo "$dist/$name.tar.gz"

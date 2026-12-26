#!/bin/sh
# Instala o Octryx a partir dos releases do GitHub (macOS e Linux, arm64 e x86_64).
#
#   curl -fsSL https://raw.githubusercontent.com/RogerFelipeNsk/octryx/main/scripts/install.sh | sh
#
# Variáveis:
#   OCTRYX_VERSION      versão a instalar (ex.: 0.1.0 ou v0.1.0); padrão: o release mais recente
#   OCTRYX_INSTALL_DIR  pasta de destino; padrão: ~/.local/bin (sem sudo)
#   OCTRYX_DOWNLOAD_URL base dos arquivos no lugar de .../releases/download/<tag> (testes, espelhos)
#
# octryx, octryxd e (no Linux) octryx-sandbox ficam na mesma pasta: o CLI e o daemon procuram uns
# aos outros ali. O checksum SHA-256 de cada arquivo é conferido antes de instalar.
set -eu

repo="RogerFelipeNsk/octryx"
install_dir=${OCTRYX_INSTALL_DIR:-"$HOME/.local/bin"}

say() { printf 'octryx-install: %s\n' "$*"; }
die() { printf 'octryx-install: erro: %s\n' "$*" >&2; exit 1; }

command -v curl >/dev/null 2>&1 || die "precisa do curl"
command -v tar >/dev/null 2>&1 || die "precisa do tar"

case "$(uname -s)" in
    Darwin) os="apple-darwin" ;;
    Linux) os="unknown-linux-gnu" ;;
    *) die "sistema não suportado: $(uname -s) (só macOS e Linux)" ;;
esac
case "$(uname -m)" in
    arm64 | aarch64) arch="aarch64" ;;
    x86_64 | amd64) arch="x86_64" ;;
    *) die "arquitetura não suportada: $(uname -m)" ;;
esac
target="$arch-$os"

version=${OCTRYX_VERSION:-}
if [ -z "$version" ]; then
    # /releases/latest redireciona para /releases/tag/<tag>: sem API e sem token.
    url=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest") \
        || die "não consegui descobrir o release mais recente"
    version=${url##*/}
fi
version=${version#v}
case "$version" in
    '' | latest | *[!0-9A-Za-z.+-]*) die "versão inválida: '$version'" ;;
esac
tag="v$version"
asset="octryx-$tag-$target.tar.gz"
base=${OCTRYX_DOWNLOAD_URL:-"https://github.com/$repo/releases/download/$tag"}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/octryx-install.XXXXXX")
trap 'rm -rf "$tmp"' EXIT INT TERM

say "baixando $asset"
curl -fsSL -o "$tmp/$asset" "$base/$asset" || die "download falhou: $base/$asset"
curl -fsSL -o "$tmp/$asset.sha256" "$base/$asset.sha256" || die "download falhou: $base/$asset.sha256"

expected=$(cut -d' ' -f1 < "$tmp/$asset.sha256")
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$tmp/$asset" | cut -d' ' -f1)
else
    actual=$(shasum -a 256 "$tmp/$asset" | cut -d' ' -f1)
fi
[ -n "$expected" ] && [ "$expected" = "$actual" ] || die "checksum não confere para $asset"

tar -xzf "$tmp/$asset" -C "$tmp"
src="$tmp/octryx-$tag-$target"
test -x "$src/octryx" || die "pacote sem o binário octryx"

mkdir -p "$install_dir"
for bin in octryx octryxd octryx-sandbox; do
    [ -f "$src/$bin" ] || continue
    # Copia para um nome temporário e renomeia: não corrompe um binário em uso.
    cp "$src/$bin" "$install_dir/.$bin.new"
    chmod 0755 "$install_dir/.$bin.new"
    mv -f "$install_dir/.$bin.new" "$install_dir/$bin"
done

marker=$(mktemp "$install_dir/.octryx-release.XXXXXX")
printf '%s\n' "$version" > "$marker"
mv -f "$marker" "$install_dir/.octryx-release"

say "instalado $("$install_dir/octryx" --version 2>/dev/null || echo "octryx $tag") em $install_dir"
case ":$PATH:" in
    *":$install_dir:"*) ;;
    *) say "adicione $install_dir ao PATH (ex.: export PATH=\"$install_dir:\$PATH\")" ;;
esac
say "se um daemon antigo estiver rodando, use 'octryx stop --all' para ele subir com a versão nova"

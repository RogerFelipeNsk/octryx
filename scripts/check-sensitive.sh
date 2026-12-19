#!/usr/bin/env bash
# Varredura determinística de segredos e dados pessoais (decisão D19 em docs/architecture.md).
#
# Uso:
#   scripts/check-sensitive.sh            # arquivos staged (git diff --cached)
#   scripts/check-sensitive.sh --all      # todos os arquivos versionados
#   scripts/check-sensitive.sh <arq>...   # arquivos específicos
#
# Sai com código 1 se encontrar algo. Não imprime o valor completo do achado.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

mode="staged"
files=()
if [[ $# -gt 0 ]]; then
  if [[ "$1" == "--all" ]]; then
    mode="all"
  else
    mode="args"
    files=("$@")
  fi
fi

case "$mode" in
  staged) while IFS= read -r f; do files+=("$f"); done < <(git diff --cached --name-only --diff-filter=ACMR) ;;
  all)    while IFS= read -r f; do files+=("$f"); done < <(git ls-files) ;;
esac

# Padrões (ERE). Cada linha: nome<TAB>regex
patterns=$(cat <<'EOF'
email	[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}
home_macos	/Users/[A-Za-z0-9._-]+
home_linux	/home/[A-Za-z0-9._-]+
openai_key	sk-[A-Za-z0-9_-]{20,}
anthropic_key	sk-ant-[A-Za-z0-9_-]{20,}
github_token	gh[pousr]_[A-Za-z0-9]{30,}
google_api_key	AIza[0-9A-Za-z_-]{30,}
aws_access_key	AKIA[0-9A-Z]{16}
slack_token	xox[abprs]-[A-Za-z0-9-]{10,}
private_key	-----BEGIN [A-Z ]*PRIVATE KEY-----
bearer_token	[Bb]earer [A-Za-z0-9._-]{20,}
EOF
)

# Ocorrências permitidas (ERE), comparadas com o trecho encontrado.
allow='(@example\.(com|org|net)|@users\.noreply\.github\.com|^/(Users|home)/(<|\.+$|example(/|$))|@anthropic\.com$)'

found=0
for f in "${files[@]}"; do
  [[ -f "$f" ]] || continue
  # Ignora binários.
  if ! grep -Iq . "$f" 2>/dev/null; then continue; fi
  while IFS=$'\t' read -r name regex; do
    while IFS= read -r hit; do
      [[ -z "$hit" ]] && continue
      line="${hit%%:*}"
      match="${hit#*:}"
      if [[ "$match" =~ $allow ]]; then continue; fi
      masked="${match:0:4}…(${#match} chars)"
      echo "SENSITIVE  $f:$line  [$name]  $masked"
      found=1
    done < <(grep -noE "$regex" "$f" 2>/dev/null || true)
  done <<< "$patterns"
done

if [[ $found -ne 0 ]]; then
  echo
  echo "Varredura falhou: mascare os itens acima (ex.: <email>, ~/...) antes de commitar."
  exit 1
fi
echo "check-sensitive: ok (${#files[@]} arquivo(s), modo $mode)"

#!/usr/bin/env bash
# Executa os checks existentes sem copiar os logs para o contexto do agente.
set -eu
cd "$(dirname "$0")/.."
case "${1:-local}" in
  local) tarefa=(scripts/check.sh) ;;
  linux) tarefa=(scripts/linux/check.sh) ;;
  dados) tarefa=(scripts/check-sensitive.sh --all) ;;
  *) echo "uso: scripts/check-resumido.sh [local|linux|dados]" >&2; exit 2 ;;
esac
umask 077
log=$(mktemp "${TMPDIR:-/tmp}/octryx-check.XXXXXXXX")
status=0
"${tarefa[@]}" >"$log" 2>&1 || status=$?
printf 'check=%s status=%s log=%s\n' "${1:-local}" "$status" "$log"
awk '
  /^Ran [0-9]+ tests? in / { python += $2 }
  /^test result: (ok|FAILED)\. [0-9]+ passed;/ {
    passou += $4; falhou += $6; ignorou += $8; suites++
  }
  /^error:|^FAILED |^FAIL: |^ERROR: |^SENSITIVE |^FALHA em:|\.\.\. FAILED$/ {
    if (!primeira) primeira=NR
  }
  END {
    if (python) printf "Python executados=%d\n", python
    if (suites) printf "Rust passaram=%d falharam=%d ignorados=%d\n", passou, falhou, ignorou
    if (primeira) printf "Primeiro diagnóstico na linha %d\n", primeira
  }
' "$log"
exit "$status"

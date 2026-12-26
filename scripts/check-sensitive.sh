#!/usr/bin/env bash
# Sem argumentos verifica o índice alterado. --all verifica o índice inteiro.
# Caminhos explícitos verificam o conteúdo em disco relativo à raiz do projeto.
set -eu
cd "$(git rev-parse --show-toplevel)"
exec python3 -I -B scripts/check_sensitive.py "$@"

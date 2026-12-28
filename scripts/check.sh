#!/usr/bin/env bash
# Executa formatação, lint e testes do workspace Cargo, parando na primeira falha.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

run_step() {
  local label="$1"
  shift
  echo "==> [check.sh] $label"
  if ! "$@"; then
    echo "FALHA em: $label" >&2
    exit 1
  fi
}

run_step "scripts e documentação" python3 -B -m unittest discover -s scripts/tests
run_step "cargo fmt --all --check" cargo fmt --all --check
run_step "cargo clippy --workspace --all-targets -- -D warnings" cargo clippy --workspace --all-targets -- -D warnings
run_step "cargo test --workspace" cargo test --workspace

echo "==> [check.sh] Todos os checks passaram."

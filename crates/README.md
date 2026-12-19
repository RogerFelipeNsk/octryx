# Workspace Rust do Octryx

Workspace Cargo (`resolver = "3"`, `edition = "2024"`, `unsafe_code = "forbid"`). Os spikes em `spikes/` ficam fora do workspace.

## Toolchain

Sem `rust-toolchain.toml`: utiliza a toolchain Rust instalada no ambiente.
Versão verificada nesta configuração: `rustc 1.99.0` / `cargo 1.99.0`.

## Crates

| Crate | Tipo | Responsabilidade |
| --- | --- | --- |
| [`octryx-core`](octryx-core) | lib | Tipos de domínio, subjects, validação de contratos, geração de JSON Schemas e máquina de estados da task. |
| [`octryx-bus`](octryx-bus) | lib | Trait `EventBus` e implementação embutida em SQLite (WAL): log append-only, dedup, assinatura ao vivo, CAS e consumers duráveis. |
| [`octryxd`](octryxd) | bin (`octryxd`) | Daemon do Core: único escritor de estado, Control API em Unix socket e recuperação de projeções. |
| [`octryx-cli`](octryx-cli) | bin (`octryx`) | Interface de linha de comando que conversa com o `octryxd` pela Control API. |

## Critérios de saída da Fase 1

| Critério | O que prova |
| --- | --- |
| Testes unitários da máquina de estados | [`crates/octryx-core/tests/state_tests.rs`](octryx-core/tests/state_tests.rs) (`every_valid_transition_in_table_updates_state_round_and_revision`, `actor_permissions_are_enforced`, `projection_apply_matches_step_by_step_transitions`) |
| Transição inválida rejeitada | [`crates/octryx-core/tests/state_tests.rs`](octryx-core/tests/state_tests.rs) (`exhaustive_invalid_transitions_are_rejected`, `terminal_states_reject_any_transition_and_event`) e [`crates/octryx-cli/tests/e2e_tests.rs`](octryx-cli/tests/e2e_tests.rs) |
| Evento duplicado ignorado | [`crates/octryx-bus/tests/bus_tests.rs`](octryx-bus/tests/bus_tests.rs) (`publish_assigns_monotonic_seq_and_deduplicates_permanently`) |
| Consumer sem ack recebe reentrega | [`crates/octryx-bus/tests/consumer_tests.rs`](octryx-bus/tests/consumer_tests.rs) (`unacked_delivery_is_redelivered_after_ack_wait_with_attempt_2`, `reopen_preserves_pending_redeliveries_and_cursor`) |
| Daemon reiniciado retoma do log | [`crates/octryxd/tests/daemon_tests.rs`](octryxd/tests/daemon_tests.rs) (`restart_and_projection_rebuild_preserve_identical_state`) e [`crates/octryx-cli/tests/e2e_tests.rs`](octryx-cli/tests/e2e_tests.rs) (`e2e_cli_and_daemon_lifecycle_without_orphans`) |

## Checks

Na raiz do repositório:

```bash
scripts/check.sh
```

O script executa em sequência (parando na primeira falha):

1. `cargo fmt --all --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo test --workspace`

Para rodar a varredura de segredos nos arquivos staged antes de commitar:

```bash
scripts/check-sensitive.sh
```

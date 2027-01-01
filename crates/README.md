# Workspace Rust do Octryx

Workspace Cargo (`resolver = "3"`, `edition = "2024"`, `unsafe_code = "forbid"`).

## Toolchain

Sem `rust-toolchain.toml`: utiliza a toolchain Rust instalada no ambiente.
O [CI](../.github/workflows/ci.yml) usa Rust 1.100 com rustfmt e Clippy.

## Crates

| Crate | Tipo | Responsabilidade |
| --- | --- | --- |
| [`octryx-core`](octryx-core) | lib | Tipos de domínio, subjects, validação de contratos, geração de JSON Schemas, projetos, restrições de acesso e máquina de estados da tarefa. |
| [`octryx-bus`](octryx-bus) | lib | Trait `EventBus` e implementação embutida em SQLite (WAL): log append-only, dedup, assinatura ao vivo, CAS, consumidores duráveis e transferência transacional das mensagens pendentes. |
| [`octryxd`](octryxd) | lib e binários `octryxd` e `octryx-sandbox` (Linux) | Daemon do Core: único escritor de estado, Control API em Unix socket e recuperação de projeções. Coordena roteamento, orçamento, revisão, resumos e limpeza das worktrees. |
| `octryx-client` | lib | Cliente compartilhado pela CLI e pelo Desktop para o socket local, decisões e configurações. |
| [`octryx-cli`](octryx-cli) | bin (`octryx`) | Interface da Control API, ponte MCP, operações de workspace, atualização e reversão de binários. |
| [`octryx-pty`](octryx-pty) | lib | Terminais, entrada, captura de saída e conexão a sessões. |
| [`octryx-adapters`](octryx-adapters) | lib | Integração com clientes, hooks, detecção de estado e geração de regras de isolamento. |
| [`octryx-checks`](octryx-checks) | lib | Escopo da entrega, inspeção de dados sensíveis e execução dos checks. |
| [`octryx-confinement`](octryx-confinement) | lib | Consulta de marcas de confinamento de processos no macOS e no Linux. |
| [`octryx-netproxy`](octryx-netproxy) | lib | Proxy local HTTP e CONNECT com domínios e credenciais por sessão. |

## Testes de referência

| Critério | O que prova |
| --- | --- |
| Testes unitários da máquina de estados | [`crates/octryx-core/tests/state_tests.rs`](octryx-core/tests/state_tests.rs) (`every_valid_transition_in_table_updates_state_round_and_revision`, `actor_permissions_are_enforced`, `projection_apply_matches_step_by_step_transitions`) |
| Transição inválida rejeitada | [`crates/octryx-core/tests/state_tests.rs`](octryx-core/tests/state_tests.rs) (`exhaustive_invalid_transitions_are_rejected`, `terminal_states_reject_any_transition_and_event`) e [`crates/octryx-cli/tests/e2e_tests.rs`](octryx-cli/tests/e2e_tests.rs) |
| Evento duplicado ignorado | [`crates/octryx-bus/tests/bus_tests.rs`](octryx-bus/tests/bus_tests.rs) (`publish_assigns_monotonic_seq_and_deduplicates_permanently`) |
| Consumer sem ack recebe reentrega | [`crates/octryx-bus/tests/consumer_tests.rs`](octryx-bus/tests/consumer_tests.rs) (`unacked_delivery_is_redelivered_after_ack_wait_with_attempt_2`, `reopen_preserves_pending_redeliveries_and_cursor`) |
| Daemon reiniciado retoma do log | [`crates/octryxd/tests/daemon_tests.rs`](octryxd/tests/daemon_tests.rs) (`restart_and_projection_rebuild_preserve_identical_state`) e [`crates/octryx-cli/tests/e2e_tests.rs`](octryx-cli/tests/e2e_tests.rs) (`e2e_cli_and_daemon_lifecycle_without_orphans`) |
| Atualização e reversão de uma instalação isolada | [Testes da CLI](octryx-cli/tests/update.rs) |
| Seleção de projeto e controle de acesso | [Workspaces](octryx-cli/tests/workspace.rs) |
| Retomada, reentrega e correlação de perguntas | [Ciclo da execução](octryxd/tests/run_resume_end_tests.rs) e [consumidores](octryx-bus/tests/consumer_tests.rs) |
| Falhas de preparação, links e limites do handoff | [Testes de retomada](octryxd/src/runs.rs) |
| Consumo, distribuição e revisão | [Contadores](octryxd/src/usage.rs), [perfis](octryxd/src/routing.rs) e [checks vinculados à entrega](octryxd/src/cycle.rs) |
| Proteção de trabalho local | [Limpeza](octryxd/tests/clean_tests.rs) |

## Checks

Na raiz do repositório:

```bash
scripts/check.sh
```

O script executa em sequência (parando na primeira falha):

1. `python3 -B -m unittest discover -s scripts/tests`
2. `cargo fmt --all --check`
3. `cargo clippy --workspace --all-targets -- -D warnings`
4. `cargo test --workspace`

Para rodar a varredura de segredos nos arquivos staged antes de commitar:

```bash
scripts/check-sensitive.sh
```

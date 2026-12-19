# Relatório da Fase 1 — Core e event bus

Execução: `EXEC-002` (branch `exec/002-fase-1`).
Data: 2026-11-20.

---

## 1. Visão geral dos crates e APIs principais

O workspace Cargo na raiz ([`Cargo.toml`](../../Cargo.toml)) usa `resolver = "3"`, `edition = "2024"`, `unsafe_code = "forbid"` em todo o workspace, e exclui [`spikes/`](../../spikes/) para preservar os spikes da Fase 0 isolados.

| Crate | Tipo | Responsabilidades e principais APIs |
| --- | --- | --- |
| [`octryx-core`](../../crates/octryx-core/src/lib.rs) | lib | Tipos de domínio (`Task`, `Limits`, `Event`, `EventDraft`, `EventBuilder`, `Message`, `Verdict`, `TaskStatus`), newtypes validados (`TaskId`, `RunId`, `EventId`, `Participant`), subjects/filtros (`Subject`, `SubjectFilter`), validação acumulada (`Task::validate()`), geração de schemas ([`schemas.rs`](../../crates/octryx-core/src/schemas.rs)) e máquina de estados pura + projeção (`transition()`, `TaskState::create()`, `TaskState::apply()` em [`state.rs`](../../crates/octryx-core/src/state.rs)). |
| [`octryx-bus`](../../crates/octryx-bus/src/lib.rs) | lib | Contrato assíncrono [`EventBus`](../../crates/octryx-bus/src/bus.rs), relógio injetável (`Clock`, `SystemClock`, `ManualClock` em [`clock.rs`](../../crates/octryx-bus/src/clock.rs)) e implementação [`SqliteBus`](../../crates/octryx-bus/src/sqlite.rs) (escritor dedicado em WAL, migração via `PRAGMA user_version`, dedup permanente por `EventId`, `subscribe` com recuperação de lag, `transaction` com CAS, consumers duráveis em [`sqlite_consumers.rs`](../../crates/octryx-bus/src/sqlite_consumers.rs), sinalização `subscribe_pending_changes` e `recover_task_projections`). |
| [`octryxd`](../../crates/octryxd/src/lib.rs) | bin (`octryxd`) | Serviço determinístico [`CoreService`](../../crates/octryxd/src/service.rs), Control API JSON-RPC 2.0 sobre Unix socket com framing NDJSON ([`rpc.rs`](../../crates/octryxd/src/rpc.rs)), ciclo de vida do daemon com validação de caminho `SUN_LEN`, lock exclusivo (`octryxd.lock`), permissões `0700`/`0600`, agendador reativo de prazos, recuperação/rebuild (`--rebuild-projections`) e desligamento limpo por `SIGINT`/`SIGTERM` ([`daemon.rs`](../../crates/octryxd/src/daemon.rs)). |
| [`octryx-cli`](../../crates/octryx-cli/src/main.rs) | bin (`octryx`) | CLI mínima (`status`, `task create\|assign\|cancel\|status`, `events tail\|list`), cliente Unix socket com distinção de `SUN_LEN` ([`client.rs`](../../crates/octryx-cli/src/client.rs)), `--data-dir`/`OCTRYX_DATA_DIR`, `--json`/NDJSON e exemplo válido em [`examples/task.json`](../../crates/octryx-cli/examples/task.json). |

Schemas JSON gerados e versionados em [`schemas/`](../../schemas/): [`task.schema.json`](../../schemas/task.schema.json), [`event.schema.json`](../../schemas/event.schema.json), [`message.schema.json`](../../schemas/message.schema.json), [`verdict.schema.json`](../../schemas/verdict.schema.json).

---

## 2. Critérios de saída da Fase 1 → testes que provam

| ID | Critério (`architecture.md` §19) | Prova automatizada |
| --- | --- | --- |
| **X1** | Testes unitários da máquina de estados | [`crates/octryx-core/tests/state_tests.rs`](../../crates/octryx-core/tests/state_tests.rs): `every_valid_transition_in_table_updates_state_round_and_revision`, `actor_permissions_are_enforced`, `projection_apply_matches_step_by_step_transitions` |
| **X2** | Transição inválida rejeitada | [`crates/octryx-core/tests/state_tests.rs`](../../crates/octryx-core/tests/state_tests.rs): `exhaustive_invalid_transitions_are_rejected`, `terminal_states_reject_any_transition_and_event`, `apply_rejects_mismatched_event_type_for_state` e [`crates/octryx-cli/tests/e2e_tests.rs`](../../crates/octryx-cli/tests/e2e_tests.rs) (erro `-32001` via CLI) |
| **X3** | Evento duplicado ignorado | [`crates/octryx-bus/tests/bus_tests.rs`](../../crates/octryx-bus/tests/bus_tests.rs): `publish_assigns_monotonic_seq_and_deduplicates_permanently` (e `reopen_preserves_log_seq_and_task_state` após reabertura) |
| **X4** | Consumer sem ack recebe reentrega | [`crates/octryx-bus/tests/consumer_tests.rs`](../../crates/octryx-bus/tests/consumer_tests.rs): `unacked_delivery_is_redelivered_after_ack_wait_with_attempt_2`, `nak_with_delay_schedules_redelivery_after_delay`, `exceeding_max_deliver_emits_single_advisory_and_stops_deliveries`, `reopen_preserves_pending_redeliveries_and_cursor` |
| **X5** | Daemon reiniciado retoma do log | [`crates/octryxd/tests/daemon_tests.rs`](../../crates/octryxd/tests/daemon_tests.rs): `restart_and_projection_rebuild_preserve_identical_state` (inclui `--rebuild-projections` e recuperação automática após `DELETE FROM task_state`) e [`crates/octryx-cli/tests/e2e_tests.rs`](../../crates/octryx-cli/tests/e2e_tests.rs) (`e2e_cli_and_daemon_lifecycle_without_orphans`) |

---

## 3. Divergências em relação a `docs/architecture.md` (§6, §7, §8)

1. **Novo prefixo `advisories` (§6).** A tabela de subjects da §6 listava `runs`, `tasks`, `agents`, `msgs`, `topics` e `requests`. Conforme a decisão do contrato da TASK-005, estouros de `max_deliver` publicam em `advisories.consumer.max_deliveries` (`Subject::advisory`), mantendo o log de advisories separado dos pedidos (`requests.*`).
2. **Restrição de `TaskId` e `RunId` sem ponto (§7, E8).** A §7 não especificava o conjunto de caracteres de `id` e `run_id`. Como o id compõe o subject (`tasks.<id>.created`, `runs.<run>.started`), pontos quebrariam a tokenização e os curingas `*` e `>`. Foi imposto `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` em `TaskId`, `RunId` e identificadores de `Participant::Agent`.
3. **ULID abreviado no exemplo de `Event` (§7).** O exemplo JSON da §7 traz `"causation_id": "01JD3K8..."` (ilustrativo com reticências). Na implementação, `EventId` exige ULID Crockford Base32 válido de 26 caracteres tanto no construtor quanto na desserialização; o teste que valida os exemplos da §7 completa esse campo para um ULID válido.
4. **Campos opcionais/default em `Task` (§7).** No exemplo JSON da §7 todos os campos estão presentes, incluindo `"assignee": "codex-1"`. Como `task.create` cria a task em `CREATED` antes da atribuição via `task.assign` (TASK-006) e ainda não há ciclo de `Run` na Fase 1, `assignee`, `run_id`, `parent` e `context` aceitam `null`/ausência via `#[serde(default)]`, enquanto `repo` (`"."`), `base_ref` (`"main"`), `checks` (`[]`) e `limits` possuem defaults consistentes com a §17.
5. **Tabela auxiliar `projections_meta` e `recover_task_projections` (§6).** Além das quatro tabelas esboçadas na §6 (`events`, `consumers`, `pending`, `task_state`), foi criada `projections_meta (name, cursor)` para que o `octryxd` execute catch-up incremental na inicialização e reconstrução completa via `--rebuild-projections` sem reprocessar o log inteiro a cada reinício.
6. **Validação em runtime sem biblioteca de JSON Schema (E7).** A §7 menciona validação por schema; na Fase 1, conforme E7, a entrada é validada por desserialização tipada (`#[serde(deny_unknown_fields)]`) + `Task::validate()`, enquanto os `.schema.json` são gerados por `schemars` e protegidos contra desatualização por teste.
7. **Comandos mínimos da CLI vs §16/§19.** A §19 citava `octryx init` e a §16 citava `octryx replay`; na Fase 1 a CLI implementa exatamente o conjunto da TASK-007 (`status`, `task create|assign|cancel|status`, `events tail|list`).

---

## 4. Limitações conhecidas e dívidas técnicas

- **Limite `SUN_LEN` do caminho do Unix socket:** Por restrição do sistema operacional (`sockaddr_un::sun_path`), o caminho completo de `<data_dir>/octryxd.sock` tem limite de **103 bytes no macOS/BSD** (107 bytes no Linux). Tanto o `octryxd` quanto a CLI `octryx` validam o comprimento antes do `bind`/`connect` via `validate_socket_path` e orientam usar `--data-dir` (ou `OCTRYX_DATA_DIR`) mais curto, distinguindo caminho longo demais de "daemon não está rodando". Ainda assim, caminhos temporários ou diretórios de projeto muito profundos não podem hospedar o socket diretamente.
- **Agendador de prazos em `octryxd`:** Corrigido na rodada 2 da TASK-006: o agendador assina `EventBus::subscribe_pending_changes()` (disparado em `fetch`, `ack`, `nak` e `process_expired`), acorda imediatamente para novas pendências ou prazos mais curtos sem polling fixo (validado por testes automatizados com `ack_wait` curto e publicação automática de `advisories.consumer.max_deliveries`) e trata falhas de `next_pending_deadline`/`process_expired` fora do shutdown como **erro fatal** (encerrando o daemon com código não zero e removendo o socket, em vez de silenciar e operar sem reentregas).
- **Eventos informativos sob `tasks.<id>.*`:** `recover_task_projections` aplica `TaskState::apply` a qualquer evento cujo subject comece com `tasks.` e tenha `task_id`. Eventos futuros sob `tasks.<id>.*` que não representem transições de estado (ex.: logs de progresso ou anexos) precisariam de filtragem ou de prefixo próprio para não falharem na projeção.
- **Superfície parcial da máquina de estados no `CoreService`:** `octryx-core::state` implementa todas as 18 transições do diagrama da §8, mas o `CoreService` da Fase 1 expõe na Control API apenas `task.create`, `task.assign`, `task.cancel` e `task.get`. Os demais eventos do ciclo (`started`, `submitted`, `checking`, `checks.*`, `approved`, `changes_requested`, `escalated`, `blocked`, `resumed`) e os guardrails (§14) entram nas Fases 2–4.
- **Paginação de `SqliteBus::list`:** A filtragem por `SubjectFilter` ocorre em Rust durante a leitura ordenada a partir de `from_seq`. Para volumes baixos/médios é simples e exato; se o log crescer muito com filtros seletivos, pode valer pré-filtragem SQL por prefixo literal antes do curinga.
- **Autenticação da Control API:** Conforme E12, na Fase 1 a proteção é apenas a permissão do diretório (`0700`) e do socket (`0600`); tokens por sessão de agente (`OCTRYX_SESSION_TOKEN`) entram na Fase 3 com o MCP edge.

---

## 5. Propostas para a arquitetura (decisão do lead antes da Fase 2)

1. **Oficializar `advisories.*` na §6.** Documentar o prefixo `advisories.*` (e o evento `advisories.consumer.max_deliveries` com `{ consumer, seq, attempts }`) na tabela de subjects da `architecture.md` §6, além de documentar a tabela `projections_meta` no esboço SQLite.
2. **Oficializar a regra de identificadores sem ponto na §7.** Registrar o padrão `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$` para `TaskId`, `RunId` e ids de agente, e substituir `"01JD3K8..."` por um ULID completo no exemplo JSON da §7.
3. **Ampliar transições para `CANCELLED` na §8.** Atualmente o diagrama da §8 só permite `CREATED -> CANCELLED` e `IN_PROGRESS -> CANCELLED`. Na prática operacional, faz falta poder cancelar tasks em `ASSIGNED` (antes do worker iniciar), `CHANGES_REQUESTED`, `BLOCKED` e `ESCALATED` (por exemplo, quando o humano desiste de uma task escalada ou bloqueada).
4. **Separar eventos de transição vs eventos informativos em `tasks.<id>.*`.** Definir na §6/§8 se apenas eventos de transição usam `tasks.<id>.<transição>` ou se `TaskState::apply` / projeção deve ignorar explicitamente tipos informativos (ou mover estes para `topics.*`/`agents.*`).
5. **Confirmar `octryx init` vs inicialização implícita do `data_dir`.** Na Fase 1 o `octryxd` cria o `data_dir` e o banco automaticamente; decidir se `octryx init` continua necessário para criar `octryx.toml` no repositório na Fase 2.

---

## 6. Números finais

### Testes por crate

| Crate | Testes | Detalhe |
| --- | ---: | --- |
| `octryx-core` | 13 | 7 em `tests/domain_tests.rs` + 6 em `tests/state_tests.rs` |
| `octryx-bus` | 13 | 6 em `tests/bus_tests.rs` + 7 em `tests/consumer_tests.rs` |
| `octryxd` | 10 | 1 unitário (`src/daemon.rs`) + 9 em `tests/daemon_tests.rs` (inclui binário `octryxd` + `SIGTERM`, agendador reativo, erro fatal e `SUN_LEN`) |
| `octryx-cli` | 3 | 2 unitários (`src/main.rs` e `src/client.rs` para `SUN_LEN`) + 1 E2E (`tests/e2e_tests.rs` com `octryxd` e `octryx`) |
| **Total workspace** | **39** | **39 passed, 0 failed** |

*(Os 15 testes de `spikes/pty-lab` — 13 unitários + 2 de integração — permanecem isolados fora do workspace e passando.)*

### Tempo total de `scripts/check.sh`

- Execução completa (`cargo fmt --all --check` + `cargo clippy --workspace --all-targets -- -D warnings` + `cargo test --workspace`, build incremental já aquecido): **`1.666s`** (`0.66s user`, `0.50s system`).

# EXEC-002 — Tarefas

Contratos das tarefas da [Fase 1](plan.md). Protocolo em [`plan.md`](plan.md), estado em [`status.yml`](status.yml), arquitetura de referência em [`docs/architecture.md`](../../../architecture.md) (§6 bus, §7 modelo de dados, §8 máquina de estados).

Todas as tarefas podem alterar também `docs/plans/executions/002-fase-1-core-bus/status.yml`, só nos campos permitidos ao worker.

**Checks padrão** (valem para todas as tarefas de código, a partir da TASK-001):

```bash
scripts/check.sh            # fmt + clippy -D warnings + testes do workspace
scripts/check-sensitive.sh  # depois do git add, antes do commit
```

---

## Decisões desta execução

Tomadas pelo lead. Siga-as; se alguma for inviável, abra uma pergunta.

| # | Decisão |
| --- | --- |
| E1 | Workspace na raiz do repositório, `resolver = "3"`, `edition = "2024"`. Crates em `crates/`. `spikes/` fica **fora** do workspace (`exclude`). |
| E2 | Crates desta fase: `octryx-core` (lib), `octryx-bus` (lib), `octryxd` (bin `octryxd`), `octryx-cli` (bin `octryx`). Nenhum outro. |
| E3 | `unsafe_code = "forbid"` em todo o workspace (lints do workspace). |
| E4 | Runtime assíncrono: `tokio`. Erros: `thiserror` nas libs, `anyhow` só nos binários. Logs: `tracing`. |
| E5 | SQLite com `rusqlite` (feature `bundled`), modo WAL, **um único escritor** (uma conexão de escrita dedicada; acesso a partir do async via thread própria ou `spawn_blocking`). Migrações versionadas por `PRAGMA user_version`. |
| E6 | Ids de evento: ULID (`ulid`). Datas: RFC 3339 com fuso, em UTC no armazenamento. |
| E7 | Os tipos Rust são a fonte da verdade. JSON Schemas gerados com `schemars` em `schemas/*.schema.json` e versionados. Um teste falha se os arquivos versionados estiverem desatualizados. Na Fase 1 não há validação por JSON Schema em runtime: a entrada é validada por desserialização tipada (`deny_unknown_fields`) mais funções `validate()`. |
| E8 | Ids de task: `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`. **Sem ponto**, porque o id vira um token de subject (`tasks.<id>.created`). Subtasks usam o campo `parent`. |
| E9 | Deduplicação permanente: `id` do evento é `UNIQUE` no log. Publicar de novo um id existente não grava nada e devolve o `seq` original com `duplicate: true`. |
| E10 | Tempo injetável: trait `Clock` com `SystemClock` e `ManualClock`. Prazos de ack e reentrega usam o `Clock`, para os testes não dependerem de `sleep`. |
| E11 | Sem polling: o daemon agenda o próximo despertar para o menor prazo pendente (ack vencido), em vez de varrer em intervalo fixo. Consumers bloqueados e assinaturas acordam por notificação. |
| E12 | Control API: Unix socket em `<data_dir>/octryxd.sock` (permissão `0600`; `data_dir` com `0700`), framing NDJSON, JSON-RPC 2.0. Na Fase 1 não há token de sessão: a autenticação é a permissão do socket, e o `source` dos eventos vindos da CLI é `human`. |
| E13 | `data_dir` padrão pelo crate `directories` (`ProjectDirs` de `octryx`), sobrescrito por `--data-dir` ou `OCTRYX_DATA_DIR`. Testes sempre usam diretório temporário. |

---

## TASK-001 — Workspace Cargo e script de checks

**Objetivo.** Criar o workspace Cargo e um script único de checks, para que todas as tarefas seguintes tenham a mesma barra de qualidade.

**Critérios de aceite**

1. `Cargo.toml` de workspace na raiz conforme E1, E2 e E3, com `[workspace.package]` (edition, license a definir como `"UNLICENSED"` por ora, repository vazio) e `[workspace.dependencies]` centralizando versões.
2. Os quatro crates criados com o mínimo para compilar (`lib.rs` ou `main.rs` com um teste trivial cada), herdando lints e metadados do workspace.
3. `spikes/` excluído do workspace: `cd spikes/pty-lab && cargo test` continua funcionando.
4. `scripts/check.sh` executável que roda, nesta ordem e parando na primeira falha: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. Saída clara de qual passo falhou.
5. `rust-toolchain.toml` **não** é criado (usa a toolchain instalada); documente a versão usada no README do workspace.
6. `crates/README.md` curto: o que é cada crate e como rodar os checks.

**Caminhos permitidos:** `Cargo.toml`, `Cargo.lock`, `crates/**`, `scripts/check.sh`, `status.yml`.

**Checks:** `scripts/check.sh`; `cd spikes/pty-lab && cargo test`.

**Limites:** `max_rounds: 3`, tempo sugerido 20 min.

---

## TASK-002 — `octryx-core`: tipos de domínio, subjects e schemas

**Objetivo.** Implementar os tipos do modelo de dados ([§7](../../../architecture.md#7-modelo-de-dados)) com validação e geração de schemas.

**Especificação**

- `Task` (contrato), `Limits`, `Event` (envelope), `Message` (`kind`: `question`, `answer`, `info`, `progress`, `artifact`), `Verdict` e `VerdictItem`, `TaskStatus`, `Participant` (`core`, `human`, ou id de agente).
- Newtypes com validação no construtor e na desserialização: `TaskId` (E8), `RunId`, `EventId` (ULID), `Subject`, `SubjectFilter`.
- `Event.source` existe no tipo, mas a API pública de construção de eventos deixa claro que quem preenche é o Core (por exemplo, um builder que recebe o `source` separadamente do conteúdo vindo de fora).

**Subjects**

- Tokens separados por `.`; cada token não vazio, com caracteres `[A-Za-z0-9_-]`.
- Filtros: `*` casa exatamente um token; `>` casa um ou mais tokens e só pode ser o último.
- Construtores para os prefixos da [§6](../../../architecture.md#subjects) (`runs`, `tasks`, `agents`, `msgs`, `topics`, `requests`) e `advisories` (novo nesta fase, ver TASK-005).

**Validação do contrato `Task`**

- `goal` não vazio; `acceptance` com pelo menos 1 item não vazio; `allowed_paths` com pelo menos 1 glob válido (validar com `globset`); `checks` pode ser vazio; `limits.max_rounds` entre 1 e 10; `max_minutes` e `max_total_minutes` maiores que zero e `max_minutes <= max_total_minutes`.
- Erros de validação retornam **todos** os problemas encontrados, cada um com o campo e o motivo.

**Schemas**

- `schemas/task.schema.json`, `event.schema.json`, `message.schema.json`, `verdict.schema.json`, gerados por um binário ou teste dedicado (ex.: `cargo run -p octryx-core --example gen-schemas`), documentado no README do crate.
- Teste que regenera em memória e compara com os arquivos versionados.

**Critérios de aceite**

1. Todos os tipos acima, com `serde` (`deny_unknown_fields` nos tipos de entrada) e `schemars`.
2. Newtypes rejeitam valores inválidos tanto no construtor quanto na desserialização.
3. Matching de subjects com testes cobrindo: casamento exato, `*`, `>`, `>` no meio (inválido), token vazio (inválido), filtro mais longo e mais curto que o subject.
4. Validação do contrato com testes para cada regra e um teste que confirma que vários erros são reportados juntos.
5. Os exemplos JSON da §7 (task, evento, veredito) desserializam com sucesso em testes (ajustando apenas o id da task se necessário).
6. Schemas gerados e versionados, com o teste de desatualização.

**Caminhos permitidos:** `crates/octryx-core/**`, `schemas/**`, `Cargo.toml`, `Cargo.lock`, `status.yml`.

**Checks:** padrão.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## TASK-003 — `octryx-core`: máquina de estados e projeção

**Objetivo.** Implementar a máquina de estados da task ([§8](../../../architecture.md#8-máquina-de-estados-da-task)) como função pura e a projeção que reconstrói o estado a partir dos eventos.

**Transições** (exatamente as do diagrama da §8):

| De | Para | Evento (`tasks.<id>.<tipo>`) | Quem pode | Efeito em `round` |
| --- | --- | --- | --- | --- |
| — | CREATED | `created` | Core | `round = 0` |
| CREATED | ASSIGNED | `assigned` | Core | — |
| ASSIGNED | IN_PROGRESS | `started` | Core | `round = 1` |
| IN_PROGRESS | SUBMITTED | `submitted` | Core | — |
| IN_PROGRESS | BLOCKED | `blocked` | Core | — |
| SUBMITTED | CHECKING | `checking` | Core | — |
| CHECKING | CHANGES_REQUESTED | `checks.failed` | Core | — |
| CHECKING | REVIEWING | `checks.passed` | Core | — |
| REVIEWING | APPROVED | `approved` | Core | — |
| REVIEWING | CHANGES_REQUESTED | `changes_requested` | Core | — |
| CHANGES_REQUESTED | IN_PROGRESS | `resumed` | Core | `round += 1` |
| IN_PROGRESS | ESCALATED | `escalated` | Core | — |
| CHANGES_REQUESTED | ESCALATED | `escalated` | Core | — |
| REVIEWING | ESCALATED | `escalated` | Core | — |
| ESCALATED | IN_PROGRESS | `resumed` | **Human** | `round = 1` (zera o contador) |
| BLOCKED | IN_PROGRESS | `resumed` | **Human** | `round = 1` (zera o contador) |
| CREATED | CANCELLED | `cancelled` | Core ou Human | — |
| IN_PROGRESS | CANCELLED | `cancelled` | Core ou Human | — |

`APPROVED` e `CANCELLED` são terminais. `TaskState` guarda também `rounds_total` (soma de todas as rodadas, nunca zera), `assignee`, `revision`, `created_at`, `updated_at` e campos reservados para guardrails futuros (`last_diff_hash`, `last_failure_sig`), inicialmente nulos.

**Especificação**

- `transition(state, to, actor, now) -> Result<TaskState, TransitionError>`: pura, sem I/O. Erros distinguem transição inexistente, ator sem permissão e estado terminal.
- `TaskState::apply(event)`: aplica um evento `tasks.<id>.*` e produz o novo estado; é o que a projeção usa. Aplicar a mesma sequência de eventos sempre produz o mesmo estado.
- `revision` incrementa em toda transição aplicada.

**Critérios de aceite**

1. Teste para **cada** transição válida da tabela, incluindo o efeito em `round` e `rounds_total`.
2. Teste que percorre **todos** os pares (estado, destino) fora da tabela e confirma a rejeição.
3. Testes de permissão: `resumed` a partir de `ESCALATED` e `BLOCKED` só com ator `Human`.
4. Teste de propriedade ou tabela: reconstruir o estado por `apply` a partir dos eventos produz o mesmo resultado que aplicar `transition` passo a passo.
5. Estados terminais rejeitam qualquer transição.

**Caminhos permitidos:** `crates/octryx-core/**`, `schemas/**`, `Cargo.toml`, `Cargo.lock`, `status.yml`.

**Checks:** padrão.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

---

## TASK-004 — `octryx-bus`: log, publish, dedup, assinatura e transações com CAS

**Objetivo.** Primeira metade do bus embutido ([§6](../../../architecture.md#6-event-bus-embutido)): o log append-only, a publicação com deduplicação, a assinatura ao vivo e as transações atômicas com CAS.

**Especificação**

- Trait `EventBus` (async) e a implementação `SqliteBus`, conforme E5 e E9. A trait deve permitir outro backend no futuro (por exemplo NATS) sem mudar quem a usa.
- Tabelas conforme o esboço da §6 (`events`, `task_state`; `consumers` e `pending` podem ser criadas aqui ou na TASK-005), com migração versionada.
- `publish(event) -> Published { seq, duplicate }`.
- `subscribe(filter, from_seq: Option<u64>) -> Stream<Event>`: entrega o histórico a partir de `from_seq` (backfill) e depois os eventos novos ao vivo, **sem lacunas nem duplicatas** na transição entre os dois. Se o canal ao vivo atrasar (`broadcast` lagged), relê do banco a partir do último `seq` entregue.
- `list(filter, from_seq, limit)` para leitura paginada.
- `transaction(...)`: numa única transação SQLite, aplica atualizações de `task_state` com CAS (`expected_revision`) e publica os eventos resultantes. Se qualquer CAS falhar, nada é gravado e o erro identifica o conflito.
- `get_task_state(id)`.

**Critérios de aceite**

1. `seq` global e monotônico; a ordem de leitura é a ordem de publicação.
2. Evento duplicado não é gravado de novo, devolve o `seq` original com `duplicate: true` e não é reentregue a assinantes.
3. Assinatura com backfill + ao vivo testada com publicações concorrentes durante a transição: nenhum evento perdido nem repetido.
4. Teste de atraso do canal ao vivo (forçar `lagged`) mostrando a recuperação pelo banco.
5. Transação com CAS: sucesso grava estado e eventos juntos; conflito não grava nada (verificado lendo o banco).
6. Reabrir o banco (simulando reinício) preserva log, `seq` e estado.
7. Filtros com `*` e `>` funcionam em `subscribe` e `list`.

**Caminhos permitidos:** `crates/octryx-bus/**`, `crates/octryx-core/**` (só se precisar de ajuste pequeno, justificado em `worker_notes`), `Cargo.toml`, `Cargo.lock`, `status.yml`.

**Checks:** padrão.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

---

## TASK-005 — `octryx-bus`: consumers duráveis, ack, reentrega e limite de entregas

**Objetivo.** Segunda metade do bus: entrega at-least-once com consumers duráveis.

**Especificação**

- `ensure_consumer(name, filter, ack_wait, max_deliver)`: cria ou confirma um consumer durável; mudar a configuração de um consumer existente é erro explícito.
- `fetch(consumer, max, wait) -> Vec<Delivery { seq, event, attempt }>`: devolve primeiro as reentregas vencidas e depois eventos novos, em ordem de `seq`; bloqueia até haver algo ou o `wait` acabar (acordando por notificação, E11).
- `ack(consumer, seq)`, `nak(consumer, seq, delay)`.
- Reentrega: entrega sem ack até `now + ack_wait` volta a ser entregue, com `attempt + 1`.
- Limite: ao exceder `max_deliver`, o evento deixa de ser entregue àquele consumer e o bus publica um advisory em `advisories.consumer.max_deliveries` com consumer, `seq` do evento original e número de tentativas.
- Agendamento: função que informa o próximo prazo pendente (para o daemon dormir até ele) e função que processa os vencidos num instante `now`.
- Tudo com `Clock` injetável (E10).

**Critérios de aceite**

1. Fluxo básico: fetch → ack → o evento não volta.
2. Sem ack: depois de `ack_wait` (avançando o `ManualClock`), o evento volta com `attempt = 2`.
3. `nak` com atraso: volta só depois do atraso.
4. Exceder `max_deliver` gera exatamente um advisory e para as entregas.
5. Dois consumers com filtros diferentes recebem cada um só os seus eventos, com cursores independentes.
6. **Reinício:** reabrir o banco com entregas pendentes sem ack; elas são reentregues depois do prazo, e o cursor continua de onde parou (nada perdido, nada novo entregue duas vezes além das reentregas esperadas).
7. `fetch` bloqueado acorda quando um evento compatível é publicado (teste sem `sleep` longo).
8. Nenhum laço de polling com intervalo fixo no código do bus.

**Caminhos permitidos:** `crates/octryx-bus/**`, `crates/octryx-core/**` (só ajuste pequeno, justificado), `Cargo.toml`, `Cargo.lock`, `status.yml`.

**Checks:** padrão.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

---

## TASK-006 — `octryxd`: serviço do Core, Control API e recuperação

**Objetivo.** Daemon mínimo que é o único escritor de estado, expõe a Control API e se recupera de reinícios a partir do log.

**Especificação**

- Binário `octryxd` em primeiro plano: `octryxd [--data-dir <dir>]`. Cria o `data_dir` e o banco se não existirem (E12, E13). Recusa iniciar se outro daemon já estiver usando o mesmo `data_dir` (lock). Encerra de forma limpa com `SIGINT`/`SIGTERM`, removendo o socket.
- **Serviço do Core** (no crate `octryxd` ou num módulo de `octryx-core` sem I/O, à escolha justificada):
  - `task.create`: valida o contrato; publica `tasks.<id>.created` e grava o `TaskState` numa transação; id duplicado é erro.
  - `task.assign`: `CREATED → ASSIGNED` com CAS; publica `tasks.<id>.assigned`.
  - `task.cancel`: transição `cancelled` com ator `human`.
  - Toda operação usa `transition()` da TASK-003; nenhuma escreve estado por fora da máquina de estados.
- **Control API** (E12), métodos:

  | Método | Parâmetros | Resultado |
  | --- | --- | --- |
  | `system.ping` | — | `{ version, uptime_ms, data_dir }` |
  | `task.create` | `{ task }` | `{ task_id, seq }` |
  | `task.assign` | `{ task_id, assignee }` | `{ revision, seq }` |
  | `task.cancel` | `{ task_id, reason }` | `{ revision, seq }` |
  | `task.get` | `{ task_id }` | `TaskState` |
  | `events.list` | `{ filter, from_seq?, limit? }` | `[Event]` |
  | `events.subscribe` | `{ filter, from_seq? }` | notificações `events.event` `{ event }` até a conexão fechar |

  Erros JSON-RPC com códigos próprios: `-32001` transição inválida, `-32002` validação falhou (com a lista de problemas), `-32003` não encontrado, `-32004` conflito de CAS.
- **Recuperação:** `task_state` é uma projeção do log. Ao iniciar, o daemon confere se a projeção está em dia (cursor de projeção) e aplica os eventos que faltam. Flag `--rebuild-projections` apaga e reconstrói tudo a partir do log.

**Critérios de aceite**

1. Testes de integração da Control API (cliente de teste no próprio crate) cobrindo todos os métodos e os quatro códigos de erro.
2. `events.subscribe` entrega histórico e eventos ao vivo para dois clientes simultâneos.
3. **Reinício:** criar e atribuir tasks, encerrar o daemon, iniciar de novo: estado e log intactos, `seq` continua.
4. **Reconstrução:** apagar as linhas de `task_state` (ou usar `--rebuild-projections`) e confirmar que o estado reconstruído é idêntico ao anterior.
5. Segundo daemon no mesmo `data_dir` é recusado com mensagem clara.
6. Socket com permissão `0600` e `data_dir` com `0700` (teste).
7. Encerramento por sinal remove o socket e não deixa processos.

**Caminhos permitidos:** `crates/octryxd/**`, `crates/octryx-core/**` e `crates/octryx-bus/**` (só ajustes justificados), `Cargo.toml`, `Cargo.lock`, `status.yml`.

**Checks:** padrão.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

---

## TASK-007 — `octryx` CLI e testes ponta a ponta

**Objetivo.** CLI mínima que fala com o daemon e testes ponta a ponta que provam o critério de saída da fase com os binários reais.

**Comandos**

| Comando | Faz |
| --- | --- |
| `octryx status` | `system.ping`; mensagem clara se o daemon não estiver rodando |
| `octryx task create -f <task.json>` | Cria a task; mostra erros de validação campo a campo |
| `octryx task assign <id> <agente>` | Atribui |
| `octryx task cancel <id> [--reason <texto>]` | Cancela |
| `octryx task status <id>` | Estado, rodada, responsável, revisão |
| `octryx events tail [--filter <subject>] [--from <seq>]` | Stream ao vivo, uma linha por evento, colorido por tipo quando a saída for um terminal |
| `octryx events list [--filter] [--from] [--limit]` | Leitura paginada |

Todos aceitam `--data-dir` e `OCTRYX_DATA_DIR`, e `--json` para saída em JSON (exceto `tail`, que emite NDJSON com `--json`).

**Critérios de aceite**

1. Todos os comandos implementados, com `--help` útil.
2. Exemplo de task válido em `crates/octryx-cli/examples/task.json`.
3. **Teste ponta a ponta** com os binários compilados (`octryxd` e `octryx`) num `data_dir` temporário:
   1. sobe o daemon; `octryx status` ok;
   2. `events tail` em segundo plano;
   3. cria e atribui uma task; o `tail` mostra `created` e `assigned`;
   4. tenta uma transição inválida (ex.: atribuir de novo) e recebe o erro de transição;
   5. publica a mesma criação duas vezes (mesmo id) e confirma o erro de id duplicado sem evento novo;
   6. encerra e reinicia o daemon; `task status` mostra o mesmo estado; `events list` mostra a mesma sequência;
   7. encerra tudo sem processos órfãos.
4. Os critérios de saída da Fase 1 estão mapeados em `crates/README.md`, apontando o teste que prova cada um.

**Caminhos permitidos:** `crates/octryx-cli/**`, `crates/README.md`, ajustes justificados em outros crates, `Cargo.toml`, `Cargo.lock`, `status.yml`.

**Checks:** padrão.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## TASK-008 — Relatório da Fase 1

**Objetivo.** Registrar o que foi construído, onde a implementação divergiu da arquitetura e o que precisa ser decidido antes da Fase 2.

**Critérios de aceite**

1. `docs/reports/fase-1-core-bus.md` com:
   - visão geral dos crates e das principais APIs (com links para o código);
   - tabela critério de saída → teste que o prova;
   - divergências em relação à `architecture.md` (§6, §7, §8) e o motivo de cada uma;
   - limitações conhecidas e dívidas técnicas;
   - **Propostas para a arquitetura**, para o lead decidir (por exemplo: o prefixo `advisories`, a regra de id de task sem ponto, transições que fizeram falta);
   - números: quantidade de testes por crate e tempo total do `scripts/check.sh`.
2. Nenhuma alteração em `architecture.md`.

**Caminhos permitidos:** `docs/reports/**`, `status.yml`.

**Checks:** revisão do lead; `scripts/check.sh` continua passando.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

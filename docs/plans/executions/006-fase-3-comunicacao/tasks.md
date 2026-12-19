# EXEC-006 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §10 (matriz de entrega, tools por papel, arbitragem, exemplo `ask`/`reply`), §14 (guardrails), D22, D26–D29; contrato em `crates/octryx-core/src/api.rs` e `crates/octryx-adapters/src/adapter.rs`; o [relatório da EXEC-005](../../../reports/fase-2c-fechamento.md).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| I1 | O daemon é a fonte de verdade das permissões: todo método da Fase 3 exige token e confere `tools_for_role` do papel da sessão (`ERR_FORBIDDEN` fora do catálogo). |
| I2 | Mensagens são eventos em `msgs.<destino>` (destino = id de sessão ou `human`), com `source` = sessão remetente (D22). Resposta tem `correlation_id` = id da pergunta e `causation_id` = id da pergunta. `depth` da resposta = `depth` da pergunta + 1; mensagem nova parte de `depth` 0. |
| I3 | `lead`, quando usado por um worker, resolve para a sessão lead que o criou (`agent.spawn`). Para o próprio lead, `lead` é erro. |
| I4 | Inbox = consumer durável por sessão no bus (`inbox-<sessão>`). `inbox.read` entrega e marca como lida; `inbox.ack` confirma; não confirmadas voltam depois do `ack_wait`. |
| I5 | Notificação injetada no terminal **não carrega o corpo** da mensagem (§10): `[octryx] <tipo> de <remetente> (#<id curto>). Use read_inbox.` Uma notificação por rajada: se houver várias pendentes, uma só com a contagem. |
| I6 | Guardrails: `depth` acima de `[guardrails] max_causal_depth` → `ERR_GUARDRAIL`; mais de `max_messages_per_minute` mensagens de uma sessão → `ERR_GUARDRAIL`. Cada disparo gera evento `agents.<id>.guardrail` com o motivo. |
| I7 | Worktree gerenciado (D29): `git worktree add -b octryx/<sessão> <data_dir>/worktrees/<sessão> <HEAD do lead>`, a partir do repositório do `workdir` do lead. O worktree **fica** quando a sessão termina. |
| I8 | Confiança gravada pelo harness (D27): antes do spawn, o daemon guarda quais `trust_entries` do adapter **não existiam**; no fim da sessão, chama `forget_trust` só para essas. |

---

## Trilha A — daemon (worker `agy-a`)

Caminhos permitidos: `crates/octryxd/**`, `crates/octryx-bus/**`, `crates/octryx-pty/**`.

### TASK-A1 — Mensagens, inbox e espera

- `agent.whoami`, `msg.send`, `msg.reply`, `inbox.read`, `inbox.ack` e `events.wait` conforme o contrato e I1–I4, com `unread` (carona) nas respostas.
- `events.wait` com `correlation_id` só volta com a resposta daquela pergunta; sem, volta com qualquer mensagem; limitado a `[mcp] wait_for_events_timeout_seconds`.
- Guardrails I6.

**Critérios de aceite**

1. Teste do fluxo `ask` → `reply` entre duas sessões (harness falso), com `correlation_id`, `causation_id`, `depth` e `source` corretos nos eventos.
2. Worker chamando `agent.spawn` ou `agent.task_create` → `ERR_FORBIDDEN`; token inválido → `ERR_INVALID_TOKEN`.
3. `events.wait` bloqueado acorda quando a resposta chega (sem polling); expira no limite.
4. Guardrails: cadeia `ask`/`reply` além da profundidade e rajada além da taxa → `ERR_GUARDRAIL` + evento.
5. Mensagem não confirmada volta a aparecer no inbox depois do `ack_wait`.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-A2 — Entrega reativa

- Ao chegar mensagem para uma sessão: `Idle` → injeta a notificação I5 (*bracketed paste* + `Enter`), respeitando a arbitragem com o humano; `Busy`, `NeedsAttention` ou humano digitando → enfileira e entrega uma notificação quando a sessão voltar a `Idle`.
- `agent.spawn` com `prompt`: o prompt é injetado (com o conteúdo, porque é a atribuição do Core) quando o worker chegar a `Idle` pela primeira vez.
- Evento `agents.<id>.message_delivered` com o canal (`inject`, `piggyback`, `wait`, `read`).

**Critérios de aceite**

1. Teste com harness falso: mensagem para sessão `Idle` aparece como notificação no terminal (sem o corpo); para sessão `Busy`, só é injetada depois da volta a `Idle`; nunca em `NeedsAttention`.
2. Várias mensagens pendentes viram uma notificação só.
3. Prompt inicial do `agent.spawn` injetado uma vez, na primeira chegada a `Idle`.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-A3 — Worktrees, `agent.spawn`, `agent.task_create` e `agent.status`

- `agent.spawn` (lead): cria o worktree I7 e sobe o worker com `managed_worktree: true`, registrando o lead como pai (I3); se houver `task_id`, atribui a task ao worker.
- `agent.task_create` (lead): cria a task com `source` = sessão lead e o pedido em `requests.task.create` (D22).
- `agent.status`: sessões da run (o lead e os workers que ele criou) com estado.
- Limpeza da confiança I8 em toda sessão (não só nas criadas por `agent.spawn`).

**Critérios de aceite**

1. Teste em repositório git temporário: `agent.spawn` cria worktree e branch, a sessão sobe nele com `managed_worktree`, e o worktree continua existindo depois que a sessão termina.
2. Teste de I8 com um adapter de teste cujas `trust_entries` apontam para um arquivo temporário: entrada que não existia é removida no fim; entrada que já existia é preservada.
3. `agent.task_create` e `agent.status` com testes.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

---

## Trilha B — servidor MCP e adapters (worker `grok-b`)

Caminhos permitidos: `crates/octryx-cli/**`, `crates/octryx-adapters/**`.

### TASK-B1 — Servidor MCP `octryx mcp` (D28)

- Substitui o stub da EXEC-005. Servidor MCP via stdio (JSON-RPC 2.0, uma mensagem por linha): `initialize` (negocia a versão do protocolo e anuncia a capacidade `tools`), `notifications/initialized`, `ping`, `tools/list` e `tools/call`.
- Lê `OCTRYX_SESSION_TOKEN` e `OCTRYX_DATA_DIR` do ambiente; `tools/list` expõe só as tools que `agent.whoami` devolver, com `inputSchema` de cada uma; `tools/call` chama o método do daemon correspondente e devolve o resultado como conteúdo de texto (JSON). Erros do daemon viram resultado com `isError: true` e mensagem clara (inclusive `ERR_FORBIDDEN` e `ERR_GUARDRAIL`).
- Toda resposta de tool inclui as mensagens não lidas (carona).
- Daemon fora do ar: o servidor responde ao `initialize`, devolve lista vazia e explica o motivo nas chamadas.

**Critérios de aceite**

1. Testes com um daemon falso e um cliente MCP no teste: handshake, lista por papel (lead vê `spawn_agent`, worker não), chamada e erro.
2. **Teste com Claude Code real** (permissões normais): uma sessão subida pelo daemon real lista as tools do Octryx (por exemplo, `claude -p` pedindo para listar as tools disponíveis com `--mcp-config` do plano). Documentar sanitizado.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B2 — Slash commands e ajustes nos adapters

- Comandos `/dispatch`, `/ask` e `/status` nos três adapters (plugin do Claude Code, skills do Codex e do `agy`), com instruções que levam o modelo a usar as tools MCP: `/dispatch <perfil> <tarefa>` monta o contrato da task (objetivo, critérios de aceite, `allowed_paths`, checks) e chama `create_task` e `spawn_agent`.
- Claude Code: regras de negação de escrita com `Edit(...)` em vez de `Write(...)` (o aviso "never matches" some).
- `trust_entries`, `trust_entry_exists` e `forget_trust` nos adapters do Claude Code (`~/.claude.json`), Codex (`~/.codex/config.toml`; descobrir empiricamente se a chave gravada é o worktree ou o repositório principal) e `agy` (settings do CLI), editando só a entrada e preservando o resto do arquivo.

**Critérios de aceite**

1. Testes dos planos com os comandos presentes.
2. Testes de `trust_*` em cópias temporárias dos arquivos de config (nunca nos reais).
3. Teste real (sanitizado): o aviso de regra `Write` sumiu na abertura do Claude Code.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## Pool

### TASK-C1 — Ponta a ponta da Fase 3 com harnesses reais

**Depende de:** todas as tarefas das trilhas. Merge da outra trilha só no seu worktree, numa branch `exec/006-b-c1` ou `exec/006-a-c1`.

- **Determinísticos** (sem modelo): worker não lista nem consegue chamar tools de lead pelo `octryx mcp`; cadeia em loop entre duas sessões é interrompida pelo guardrail.
- **Com harness real** (`#[ignore]`, executados e registrados): num repositório git temporário, um Claude Code **lead** subido pelo daemon recebe (por injeção) a instrução para usar `/dispatch` ou `spawn_agent` subindo um worker (Codex ou `agy`) com um prompt que o mande perguntar algo ao lead com `ask` e esperar a resposta com `wait_for_events`. Esperado: task criada, worktree gerenciado, notificação injetada no lead, `reply`, worker recebe a resposta. Prompts mínimos e explícitos; até 3 tentativas por causa da variação dos modelos, registrando cada uma.
- `shasum` das configs globais dos harnesses antes e depois: iguais.

**Caminhos permitidos:** `crates/octryx-cli/tests/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-C2 — Relatório da EXEC-006

`docs/reports/fase-3-comunicacao.md`: o que foi construído, como usar, critério de saída da Fase 3 com evidência, comportamento real dos modelos com as tools (o que funcionou, o que precisou de várias tentativas), limitações e propostas.

**Caminhos permitidos:** `docs/reports/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

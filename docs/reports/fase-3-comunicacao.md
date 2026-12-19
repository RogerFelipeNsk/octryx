# Fechamento da Fase 3 — Comunicação reativa (`EXEC-006`)

Relatório da execução **EXEC-006** do Octryx (`exec/006-a-c1`, combinando Trilha A `exec/006-a` e Trilha B `exec/006-b` a partir do contrato `e02c3f6`). A Fase 3 entrega a camada completa de comunicação MCP entre agentes no mesmo run: transporte via Control API e inbox durável no daemon, entrega reativa sem polling no PTY, worktrees gerenciados com `spawn_agent` e limpeza automática de confiança nos arquivos globais dos harnesses.

## O que foi construído

### Trilha A — Daemon, barramento, entrega reativa e worktrees (`agy-a`)

1. **`TASK-A1` — Mensagens, inbox e espera (`7aefe5f`)**
   - **`crates/octryx-bus`**: migração para esquema v3 com a tabela `inbox_deferred` e métodos `fetch_correlated` (preserva em ordem mensagens não correlacionadas enquanto entrega apenas a resposta com o `correlation_id` esperado), `count_unread` e `get_event_by_id`. Ajuste no scheduler do daemon (`crates/octryxd/src/daemon.rs`) para não girar em CPU quando há pendentes reentregáveis sem exceder `max_deliver`.
   - **`crates/octryxd` (`src/sessions.rs`, `src/rpc.rs`)**: implementação dos métodos RPC `agent.whoami`, `msg.send`, `msg.reply`, `inbox.read`, `inbox.ack` e `events.wait`, além da checagem de autorização por papel (decisão I2) e validação estrita de `OCTRYX_SESSION_TOKEN` (`ERR_INVALID_TOKEN` / `ERR_FORBIDDEN`). Resolução lógica de `to = "lead"` para o `lead_session_id` pai (I3).
   - **Inbox durável & guardrails (I6)**: criação do consumidor durável `inbox-<sessão>` por sessão com reentrega após `ack_wait`; aplicação de `max_causal_depth` e `max_messages_per_minute` retornando `ERR_GUARDRAIL` e publicando o evento `agents.<id>.guardrail`.
   - **Testes**: `crates/octryx-bus/tests/consumer_tests.rs` (8 testes) e `crates/octryxd/tests/messaging_tests.rs` (5 testes), mais cobertura extra em `daemon_tests.rs`.

2. **`TASK-A2` — Entrega reativa (`c5fd1f7`)**
   - **`crates/octryx-bus`**: adição de `unread_event_ids` para contabilização sem consumo precoce.
   - **`crates/octryxd/src/sessions.rs`**: assinatura reativa em `msgs.<sessão>` sem polling:
     - **Em `Idle`**: injeta notificação concisa (sem o corpo da mensagem, decisão I5) via `PtySession::paste` + Enter após janela curta de coalescência para agrupar rajadas em uma única notificação, respeitando a janela de arbitragem de 2s de digitação humana.
     - **Em `Busy` / `NeedsAttention` / `events.wait` ativo**: não interrompe nem injeta redundância no terminal; o agente lê no próprio canal (`wait`, `read` ou `piggyback`).
     - **Prompt inicial**: injetado uma única vez na primeira transição para `Idle`.
     - **Auditoria**: eventos `agents.<id>.message_delivered` diferenciando os canais `inject`, `piggyback`, `wait` e `read`.
   - **Testes**: `crates/octryxd/tests/reactive_delivery_tests.rs` (3 testes determinísticos).

3. **`TASK-A3` — Worktrees gerenciados, `agent.spawn`, `agent.task_create`, `agent.status` e limpeza I8 (`c823c3a`)**
   - **`crates/octryxd` (`src/sessions.rs`, `src/rpc.rs`)**:
     - `agent.spawn`: cria worktree gerenciado em `<data_dir>/worktrees/<sessão>` na branch `octryx/<sessão>` (`git worktree add`, decisão I7), seta `managed_worktree: true`, vincula `lead_session_id`, atribui `task_id` via `CoreService::assign_task_from` quando informado e lê `octryx.toml` no diretório do lead como fallback. Os worktrees são mantidos no disco após a saída da sessão.
     - `agent.task_create` (D22): cria task com `source = lead` via `CoreService::create_task_from`.
     - `agent.status`: retorna o status consolidado do lead e dos workers do run.
     - **Limpeza de confiança (I8)**: registra entradas pré-existentes sob `trust_lock` antes do spawn e executa `forget_trust` no encerramento de cada sessão para remover somente as entradas criadas durante a sessão.
   - **Testes**: `crates/octryxd/tests/worktree_and_agent_tests.rs` (2 testes).

### Trilha B — Servidor MCP stdio e adapters (`grok-b`, aprovada em `exec/006-fase-3`)

4. **`TASK-B1` — Servidor MCP `octryx mcp` (`93abd05`)**
   - **`crates/octryx-cli` (`src/mcp.rs`, `src/main.rs`)**: shim JSON-RPC 2.0 sobre NDJSON em stdin/stdout (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`). Nunca inicia o daemon.
   - Filtra `tools/list` dinamicamente pelo catálogo devolvido por `agent.whoami` (`lead` enxerga as 9 tools; `worker` enxerga 7, sem `create_task` nem `spawn_agent`). Erros do daemon viram resposta MCP com `isError: true`. Quando o daemon está fora do ar, `initialize` responde normalmente, `tools/list` retorna lista vazia e `tools/call` explica a indisponibilidade.
   - **Testes**: `crates/octryx-cli/tests/mcp.rs` (3 determinísticos com daemon falso + 1 `#[ignore]` com Claude Code real).

5. **`TASK-B2` — Slash commands, regras de `Edit` e `trust_*` nos adapters (`3a68d15`)**
   - **`crates/octryx-adapters` (`src/commands.rs`, `claude.rs`, `codex.rs`, `antigravity.rs`, `trust.rs`)**:
     - Geração dos comandos `/dispatch`, `/ask` e `/status` nos três adapters (comandos do plugin no Claude; skills `.agents/skills/octryx-*` no Codex e `.agents/plugins/octryx/skills/*` no Antigravity).
     - No Claude, remoção de `Write(...)` das regras `deny` usando apenas `Edit(...)`, eliminando o aviso `never matches`.
     - Implementação de `trust_entries`, `trust_entry_exists` e `forget_trust` para `~/.claude.json`, `~/.codex/config.toml` e `~/.gemini/antigravity-cli/settings.json`, preservando entradas e chaves de usuário.
   - **Testes**: unitários em `trust.rs`, suítes em `crates/octryx-adapters/tests/{claude,codex,antigravity}.rs` e `crates/octryx-cli/tests/claude_rules.rs` (incluindo `real_claude_edit_deny_has_no_write_never_matches_warning`).

### Pool — Validação ponta a ponta (`agy-a`)

6. **`TASK-C1` — Ponta a ponta da Fase 3 com harnesses reais (`39239b8`)**
   - Branch `exec/006-a-c1` combinando `exec/006-a` + merge `--no-ff` de `exec/006-b` (`1f9ce00`).
   - **`crates/octryx-cli/tests/e2e_fase3.rs`**:
     - `worker_cannot_list_or_call_lead_tools_via_octryx_mcp`: valida contra daemon real que `octryx mcp` com token de worker não lista `create_task`/`spawn_agent` e recebe `ERR_FORBIDDEN` ao forçar a chamada.
     - `message_loop_between_two_sessions_is_stopped_by_guardrail`: duas sessões trocando `ask`/`reply` até exceder `max_causal_depth`, validando `ERR_GUARDRAIL` e o evento `agents.<id>.guardrail`.
     - `real_claude_lead_dispatches_agy_worker_ask_reply_flow` (`#[ignore]`): valida em repositório git temporário o fluxo completo entre **Claude Code** (`lead`) e **Antigravity (`agy`)** (`worker`) com permissões normais e checagem de `shasum` das configurações globais antes e depois.

## Como usar

1. **Inicializar e subir o lead** em um repositório git com `octryx init`:
   ```bash
   octryx spawn claude --role lead --managed-worktree --workdir .
   ```
2. **Dentro do lead**, usar os slash commands `/dispatch`, `/ask` e `/status` ou chamar diretamente as tools MCP `create_task`, `spawn_agent`, `status`, `send`, `ask`, `reply`, `read_inbox`, `ack` e `wait_for_events`.
3. **Subir manualmente um servidor MCP** (usado pelos adapters via `mcp_config` / `--mcp-config`):
   ```bash
   OCTRYX_DATA_DIR=/caminho/data-dir OCTRYX_SESSION_TOKEN=<token> octryx mcp
   ```
4. **Workers** recebem worktree isolado em `<data_dir>/worktrees/<sessão>` (branch `octryx/<sessão>`) preservado após o término para inspeção/merge, comunicam-se com o lead via `ask to="lead"` e aguardam respostas com `wait_for_events`.
5. **Executar o E2E real** (opcional, requer `claude` e `agy` autenticados; não usa auto-aprovação):
   ```bash
   cargo test -p octryx-cli --test e2e_fase3 real_claude_lead_dispatches_agy_worker_ask_reply_flow -- --ignored --nocapture
   ```

## Critérios de saída da Fase 3 (`X1`–`X5`)

| Critério | Descrição | Evidência observada |
|---|---|---|
| **X1** | `/dispatch` (ou `spawn_agent`) num lead real cria task válida e sobe o worker num worktree gerenciado | `real_claude_lead_dispatches_agy_worker_ask_reply_flow` (tentativa 2): Claude Code real chamou `create_task` (`tasks.T-E2E-1.created`) e `spawn_agent` (`tasks.T-E2E-1.assigned`), criando `<data_dir>/worktrees/<worker_id>`; complementado por `agent_spawn_creates_managed_worktree_assigns_task_resolves_lead_and_keeps_worktree`. |
| **X2** | Worker real faz `ask` ao lead, o lead é acordado por injeção, responde com `reply` e o worker continua | `real_claude_lead_dispatches_agy_worker_ask_reply_flow` (tentativa 2, 18 eventos): `ask=true` (`msgs.<lead>` com `expects_reply=true`), `inject_lead=true` (`agents.<lead>.message_delivered` `channel=inject`), `reply=true` (`msgs.<worker>` com `correlation_id`), `worker_rx=true` (`agents.<worker>.message_delivered` via `wait`/`read`/`inject`); mais `reactive_delivery_tests` e `messaging_tests`. |
| **X3** | Worker não lista nem consegue chamar tools de lead | `worker_cannot_list_or_call_lead_tools_via_octryx_mcp` em `e2e_fase3.rs` contra daemon real (worker lista apenas as 7 tools permitidas e `tools/call` em `create_task`/`spawn_agent` retorna `isError=true` com `ERR_FORBIDDEN`), além de `permissions_and_invalid_tokens_are_enforced_by_daemon` e `handshake_list_call_and_errors_by_role`. |
| **X4** | Cadeia de mensagens em loop é interrompida pelo guardrail | `message_loop_between_two_sessions_is_stopped_by_guardrail` em `e2e_fase3.rs` (`octryx mcp` contra daemon real) e `guardrails_block_excess_causal_depth_and_message_rate_with_events` em `messaging_tests.rs` (`ERR_GUARDRAIL` + evento `agents.<id>.guardrail`). |
| **X5** | Configs globais dos harnesses idênticas antes e depois dos testes reais (D27/I8) | SHA-1 verificado antes e depois do teste E2E real e com `ConfigGuard`: `~/.claude.json` (`09faebc36be4c42e8d1b11146a59c8cd3bfe6b3c`), `~/.codex/config.toml` (`0c3d578fd24656b053437c023444e14e47899c3c`) e `~/.gemini/antigravity-cli/settings.json` (`4d9b0db7fee0f44b99edaa2846e4def8fbf71d72`), além de `trust_cleanup_i8_removes_only_entries_created_during_session`. |

## Comportamento dos modelos reais com as tools

- **Claude Code (`lead`)**:
  - Recebeu `--allowedTools` restrito exclusivamente às 9 tools `mcp__octryx__*` (permissões normais para edição/shell, sem `--dangerously-skip-permissions`).
  - Na tentativa 1 e na tentativa 2 do `e2e_fase3`, chamou `create_task` e `spawn_agent` imediatamente após a injeção do prompt inicial e encerrou o turno conforme instruído. Quando recebeu a notificação reativa de inbox em `Idle`, acordou, leu o inbox, enviou `reply` e deu `ack`.
  - No teste `real_claude_lists_octryx_tools_via_mcp_config` (`TASK-B1`), listou corretamente as tools MCP via `--mcp-config` / `--strict-mcp-config` em ~5s.
  - Em `real_claude_edit_deny_has_no_write_never_matches_warning` (`TASK-B2`), iniciou sem o aviso `Write(...) never matches`.
- **Antigravity (`agy`, `worker`)**:
  - Por rodar em permissões normais sem pré-aprovação das tools `mcp(octryx*)` em `--settings`, o `agy` exibiu no PTY o prompt interativo `Allow calling this tool?` para `octryx_octryx/ask` e depois para `octryx_octryx/wait_for_events`. O teste `e2e_fase3` simulou a confirmação do operador humano via `octryx attach` enviando `\r` apenas quando o prompt mostrava `octryx_octryx/` (`mcp_approvals=2` na tentativa 2).
  - **Tentativa 1 (falha observada, 12 eventos)**: antes de invocar a tool `ask`, o modelo no `agy` leu os arquivos `.agents/plugins/octryx/mcp_config.json` e esquemas pelo caminho canônico `/private/var/folders/...`, disparando o modal `File access` (`Reason: outside workspace`) por diferença entre `/var` (symlink usado no `trustedWorkspaces`) e `/private/var`, causando timeout aos 110s.
  - **Tentativa 2 (sucesso, 18 eventos, 151.56s no total das duas tentativas)**: o modelo chamou diretamente `octryx_octryx/ask` e `octryx_octryx/wait_for_events`, aprovadas seletivamente no PTY, concluindo o ciclo completo `task -> spawn -> ask -> inject -> reply -> worker_rx`.

## Limitações conhecidas

1. **Codex com `--data-dir` customizado**: `CodexAdapter::prepare` lista apenas `"OCTRYX_SESSION_TOKEN"` em `mcp_servers.octryx.env_vars` (sem `"OCTRYX_DATA_DIR"`). Com o `--data-dir` padrão funciona, mas com diretórios temporários (como nos testes E2E) o subprocesso `octryx mcp` lançado pelo Codex não enxerga `OCTRYX_DATA_DIR`. Por isso a suíte E2E real da C1 usou `agy` como worker.
2. **Permissão e detecção de MCP no Antigravity (`agy`)**: `AntigravityAdapter` ainda não inclui regra `allow` para `mcp(octryx*)` nem o `AgyDetector` reconhece `"Allow calling this tool?"` para transicionar a sessão de `Busy` para `NeedsAttention` quando o usuário precisa aprovar uma chamada MCP manualmente.
3. **Caminhos `/var` vs `/private/var` no macOS**: embora `managed_worktree_passes_logical_and_resolved_trusted_paths` passe ambos os caminhos em `trustedWorkspaces`, o `agy` ainda exibiu `Reason: outside workspace` ao tentar abrir arquivos em `/private/var/.../.agents/...` na tentativa 1.
4. **Compatibilidade temporária `octryx-ping` no Codex**: `CodexAdapter` ainda materializa `.agents/skills/octryx-ping/` além de `dispatch`/`ask`/`status` porque `crates/octryxd/tests/session_service_tests.rs` continua verificando esse nome legado.
5. **Confiabilidade intrínseca de LLMs**: testes `#[ignore]` dependem de disponibilidade de rede/autenticação e comportamento do modelo (na execução da C1, a tentativa 1 explorou arquivos extras e só a tentativa 2 concluiu diretamente).

## Próximos passos e propostas

1. **Codex + `--data-dir`**: adicionar `"OCTRYX_DATA_DIR"` (quando definido) em `mcp_servers.octryx.env_vars` no `CodexAdapter` e estender `e2e_fase3.rs` para cobrir `codex` também com `--data-dir` isolado.
2. **UX de MCP no `AntigravityAdapter`**: avaliar incluir `Allow calling this tool?` nos padrões de `NeedsAttention` do `AgyDetector` (e opcionalmente permitir apenas `mcp(octryx*)` via configuração explícita quando desejado pelo operador), para que o lead/usuário seja notificado quando um worker `agy` aguarda aprovação MCP.
3. **Limpar skill legada `octryx-ping`**: atualizar `crates/octryxd/tests/session_service_tests.rs` para verificar `octryx-dispatch`/`octryx-ask`/`octryx-status` e remover a geração residual de `octryx-ping` no `CodexAdapter`.
4. **Merge final da EXEC-006**: revisar `TASK-A1`, `TASK-A2`, `TASK-A3`, `TASK-C1` e `TASK-C2` e integrar `exec/006-a-c1` na `exec/006-fase-3` / `main`.

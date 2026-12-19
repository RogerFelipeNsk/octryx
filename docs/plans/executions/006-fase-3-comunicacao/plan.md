# EXEC-006 — Fase 3: Comunicação reativa

> A fase em que um agente passa a conseguir falar com outro. Mesmo modo das EXEC-004 e 005: o lead sobe e supervisiona os dois workers em modo não interativo, com auto-aprovação autorizada pelo humano.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-006` |
| Fase do roadmap | [Fase 3 — Comunicação reativa](../../../architecture.md#fase-3--comunicação-reativa) |
| Lead | Claude Code, checkout principal, branch `exec/006-fase-3` |
| Worker `agy-a` | Antigravity (`gemini-4-hydrogen-high`), **Trilha A (daemon)**, worktree `../octryx-wt-a`, branch `exec/006-a` |
| Worker `grok-b` | Cursor Agent (`cursor-grok-4.6-high`), **Trilha B (servidor MCP e adapters)**, worktree `../octryx-wt-b`, branch `exec/006-b` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |
| Decisões novas | D28 (MCP próprio em JSON-RPC) e D29 (worktrees gerenciados) em [`architecture.md`](../../../architecture.md#20-registro-de-decisões) |

**Critério de saída da Fase 3:** `/dispatch` no lead cria uma task válida e sobe o worker; cenário ponta a ponta em que um worker faz `ask` ao lead, o lead é acordado por injeção, responde com `reply` e o worker continua; worker não consegue chamar tools de lead; cadeia de mensagens em loop é interrompida pelo guardrail.

## Preparação feita pelo lead

Commit na `exec/006-fase-3`:

- `octryx-core::api`: métodos `agent.whoami`, `msg.send`, `msg.reply`, `inbox.read`, `inbox.ack`, `events.wait`, `agent.task_create`, `agent.spawn`, `agent.status`; erros `ERR_FORBIDDEN` e `ERR_GUARDRAIL`; nomes das tools (`api::tools`) e o catálogo por papel (`tools_for_role`); endereços `lead` e `human`; payload `agents.<id>.message_delivered`.
- `octryx-adapters`: `Adapter::trust_entries`, `trust_entry_exists` e `forget_trust` com implementação padrão (D27, limpeza da confiança gravada na config global), e o tipo `TrustEntry`.

**Não altere os arquivos de contrato.** Se algo não servir, abra uma pergunta.

## Protocolo

O mesmo da [EXEC-005](../005-fase-2c-fechamento/plan.md). Lembretes:

- Rodar harness real (sem auto-aprovação) é obrigatório onde a tarefa pede.
- **Nenhum teste pode alterar de forma permanente uma config global de harness.** Testes que fazem um harness aceitar "confiar nesta pasta" rodam com config isolada (por exemplo `CODEX_HOME` temporário) ou registram e restauram o arquivo, e o worker confere com `shasum` antes e depois.
- **Nunca confirme opções de atualização, instalação ou login** em modais de harness; use só `Esc` ou a opção de pular.
- Caminhos fictícios de home usam o nome reservado `example` (`/Users/example`), aceito pela varredura.

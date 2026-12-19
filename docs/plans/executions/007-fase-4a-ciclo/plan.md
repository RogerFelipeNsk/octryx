# EXEC-007 — Fase 4, parte A: ciclo de execução e revisão

> Fecha o ciclo da v1 (D7, §11): o worker entrega com um commit, o Core roda os checks determinísticos, um revisor oneshot avalia, e a task volta com ajustes ou é aprovada, sempre sob os guardrails. Pausa, checkpoint e retomada ficam para a EXEC-008 (Fase 4b). Mesmo modo das execuções anteriores: o lead sobe e supervisiona os dois workers.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-007` |
| Fase do roadmap | [Fase 4 — Ciclo de execução e revisão](../../../architecture.md#fase-4--ciclo-de-execução-e-revisão), parte A |
| Lead | Claude Code, checkout principal, branch `exec/007-fase-4a` |
| Worker `agy-a` | Antigravity (`gemini-4-hydrogen-high`), **Trilha A (daemon e checks)**, worktree `../octryx-wt-a`, branch `exec/007-a` |
| Worker `grok-b` | Cursor Agent (`cursor-grok-4.6-high`), **Trilha B (adapters, CLI e MCP)**, worktree `../octryx-wt-b`, branch `exec/007-b` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |

**Critério de saída da EXEC-007** (parte A do critério da Fase 4): ciclo `created → submitted → checks.failed → changes_requested → submitted → checks.passed → approved` com agente falso; estouro de `max_rounds` termina em `ESCALATED` com notificação; worker não consegue aprovar nem mudar estado diretamente; um ciclo real (worker e revisor reais) chega a um estado final; nenhum laço de polling no código.

## Preparação feita pelo lead

Commit na `exec/007-fase-4a`:

- Crate novo **`octryx-checks`** (esqueleto, com `globset`, `regex` e `sha2` travados) e dependência dele no `octryxd`.
- `octryx-core::api`: `task.signal` (`TaskSignal`: `submitted`, `progress`, `blocked`), `system.stop_all`, tools `submit` e `report_progress` no catálogo do worker, e os payloads `CheckResult`, `TaskChecksPayload`, `TaskVerdictPayload` e `TaskGuardrailPayload`.
- `octryx-core::config`: seções `[notify]` (comando com `{title}`/`{message}`, eventos que notificam) e `[checks]` (timeout, varredura sensível, linhas de saída).
- `octryx-adapters`: `Adapter::oneshot_plan` e `Adapter::parse_oneshot_output` (padrão: `AdapterError::Unsupported`).

**Não altere os arquivos de contrato.** Se algo não servir, abra uma pergunta.

## Protocolo

O mesmo da [EXEC-006](../006-fase-3-comunicacao/plan.md), com as mesmas regras: harness real obrigatório onde pedido (sem auto-aprovação); nenhuma alteração permanente em config global de harness (conferir com `shasum`); nunca confirmar atualização, instalação ou login; caminhos fictícios com o nome `example`.

Regra adicional: **nenhum teste executa de verdade um comando destrutivo, nem cria commits fora de repositórios temporários.**

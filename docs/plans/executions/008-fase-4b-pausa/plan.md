# EXEC-008 — Fase 4, parte B: pausa, checkpoint e retomada

> Fecha a Fase 4 e, com ela, a v1: a run pode ser pausada a qualquer momento sem perder trabalho, retomada depois (inclusive com o lead em outro harness) e encerrada; uma queda do daemon é recuperada a partir do log. Mesmo modo das execuções anteriores: o lead sobe e supervisiona os dois workers.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-008` |
| Fase do roadmap | [Fase 4](../../../architecture.md#fase-4--ciclo-de-execução-e-revisão), parte B; desenho em [§13](../../../architecture.md#13-ciclo-de-vida-da-run-pausa-checkpoint-e-retomada) |
| Lead | Claude Code, checkout principal, branch `exec/008-fase-4b` |
| Worker `agy-a` | Antigravity (`gemini-4-hydrogen-high`), **Trilha A (daemon)**, worktree `../octryx-wt-a`, branch `exec/008-a` |
| Worker `grok-b` | Cursor Agent (`cursor-grok-4.6-high`), **Trilha B (adapters, CLI e MCP)**, worktree `../octryx-wt-b`, branch `exec/008-b` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |

**Critério de saída** (parte B do critério da Fase 4): run pausada no meio de uma rodada é retomada sem perder alterações do worktree nem mensagens do inbox; retomada com o lead em outro harness; daemon morto durante a run recupera o estado a partir do log; `/end` encerra a run.

## Preparação feita pelo lead

Commit na `exec/008-fase-4b`:

- `octryx-core::api`: métodos `run.list`, `run.get`, `run.pause`, `run.resume`, `run.end` e `agent.handoff_done`; `RunStatus`, `PauseReason`, `RunInfo`, `CheckpointManifest`, `ManifestSession`, `RunPauseParams`, `RunResumeParams`, `RunResumeResult`, `HandoffDoneParams`; tools `pause_run` e `end_run` (lead) e `handoff_done` (lead e worker). **Convenção: `run_id` = `run-<id da sessão lead original>`.**
- `octryx-adapters`: `Adapter::resume_args` (padrão: `None`).
- `octryx mcp`: entradas de catálogo das três tools novas (o repasse ao daemon é da TASK-B2).

**Não altere os arquivos de contrato.** Se algo não servir, abra uma pergunta.

## Protocolo

O mesmo da [EXEC-007](../007-fase-4a-ciclo/plan.md): harness real obrigatório onde pedido (sem auto-aprovação), nenhuma alteração permanente em config global (conferir com `shasum`), nunca confirmar atualização, instalação ou login, caminhos fictícios com `example`, nenhum comando destrutivo real e nenhum commit fora de repositórios temporários.

Lições da EXEC-007 que viram regra:

- **Todo teste que envolve processo externo (git com hook, harness, daemon) tem timeout explícito.** Em testes `tokio`, subprocessos são assíncronos (`tokio::process::Command`), para não bloquear o runtime.
- O lead mantém um vigia: processo de teste com mais de 15 minutos é encerrado.

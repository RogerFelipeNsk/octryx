# EXEC-005 — Fase 2, parte C: fechamento e política

> Fecha as pendências que os testes com harness real revelaram na EXEC-004 e entrega a primeira versão da política de comandos (D26) e do tratamento de modais de inicialização (D27). Mesmo modo da EXEC-004: o lead sobe e supervisiona os dois workers em modo não interativo, com auto-aprovação autorizada pelo humano.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-005` |
| Lead | Claude Code, checkout principal, branch `exec/005-fase-2c` |
| Worker `agy-a` | Antigravity (`gemini-4-hydrogen-high`), **Trilha A (daemon e configuração)**, worktree `../octryx-wt-a`, branch `exec/005-a` |
| Worker `grok-b` | Cursor Agent (`cursor-grok-4.6-high`), **Trilha B (adapters e CLI)**, worktree `../octryx-wt-b`, branch `exec/005-b` |
| Estado único | `status.yml` no checkout principal (caminho absoluto no prompt) |
| Tarefas | [`tasks.md`](tasks.md) |
| Decisões | D26 e D27 em [`architecture.md`](../../../architecture.md#20-registro-de-decisões) |

## Preparação feita pelo lead

Commit na `exec/005-fase-2c`:

- `octryx-core::session`: `StartupDialog` e `StartupDialogKind` (D27).
- `octryx-core::api`: `SessionSpawnParams.managed_worktree`; `HookAction`, `HookDecision` e `HookReportResult.decision` (D26); payloads `AgentStartupDialogPayload` (`agents.<id>.startup_dialog`) e `AgentCommandDecisionPayload` (`agents.<id>.command_decision`).
- `octryx-core::config`: seção `[policy]` (`deny_patterns`, `ask_patterns`, `trusted_workdirs`, `max_auto_responses`) com padrões.
- `octryx-adapters`: `StateDetector::on_startup_screen` e `Adapter::hook_output` com implementação padrão (não fazem nada), já repassados pelo `Deduping`.

**Não altere esses arquivos de contrato**; a exceção é a TASK-A1, que pode mudar os padrões de `env_allow` em `config.rs`.

## Protocolo

O mesmo da [EXEC-004](../004-fase-2b-integracao/plan.md) (modo não interativo, estado único pelo caminho absoluto, nunca commitado por workers, reivindicação do pool, entrega com `check.sh` → `git add` restrito → `check-sensitive.sh` → commit → `status.yml`, sem dependências novas).

Duas correções de entendimento vindas da EXEC-004:

- **Rodar harness real é permitido e, nas tarefas que pedem, obrigatório.** O que é proibido é rodar o harness **de teste** com auto-aprovação total. Rode-os com permissões normais e prompts mínimos.
- **Fique nos caminhos permitidos.** Se a integração exigir mexer fora deles, registre em `worker_notes` o arquivo, o motivo e a mudança.

## Regras de segurança

As da EXEC-004. Ao testar a política de comandos, **nunca execute de verdade** um comando destrutivo: use comandos que a política deve bloquear contra alvos inofensivos (por exemplo, `git push` num repositório temporário sem remoto) e confirme que foram bloqueados antes de rodar.

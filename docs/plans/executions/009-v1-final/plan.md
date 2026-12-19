# EXEC-009 — Fechamento da v1: segurança e lacunas finais

> Última execução da v1. A Control API passa a identificar o processo que chama: ações do humano, vindas de dentro de uma sessão de agente, são recusadas. Os pedidos `ask` vão para uma fila de aprovação humana, e os workers não mexem em branches que não sejam as suas. Entram também os atalhos que faltavam e o README de uso. Mesmo modo das execuções anteriores: o lead sobe e supervisiona os dois workers.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-009` |
| Lead | Claude Code, checkout principal, branch `exec/009-v1-final` |
| Worker `agy-a` | Antigravity (`gemini-4-hydrogen-high`), **Trilha A (daemon)**, worktree `../octryx-wt-a`, branch `exec/009-a` |
| Worker `grok-b` | Cursor Agent (`cursor-grok-4.6-high`), **Trilha B (adapters, CLI, launcher e README)**, worktree `../octryx-wt-b`, branch `exec/009-b` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |

**Critério de saída:** um processo dentro de uma sessão de agente não consegue executar ações do humano pela Control API (cancelar task, matar sessão, attach, kill switch, retomar ou encerrar a run alheia, decidir aprovações). Um comando `ask` espera a decisão humana e expira em negação. O worker não atualiza refs fora da própria branch. Atalhos `Ctrl-] a`, `Ctrl-] e` e `Ctrl-] t` funcionando. README descrevendo o uso real da v1.

## Preparação feita pelo lead

Commit na `exec/009-v1-final`:

- `octryx-core::api`: `MethodClass`, `approval.list`/`approval.decide`, `ApprovalRequest`, `ApprovalListResult`, `ApprovalDecideParams`, `ApprovalOutcome`, `RunEndParams` (com `token` para a tool `end_run`) e `ENV_ALLOWED_REF`.
- `octryx-core::config`: `[policy] approval_timeout_seconds` (padrão 120).
- `nix` com o recurso `socket` no workspace e como dependência do `octryxd`, para pegar o PID do processo do outro lado do socket (`LocalPeerPid` no macOS, `PeerCredentials` no Linux) e o `getsid`.

**Não altere os arquivos de contrato.** Se algo não servir, abra uma pergunta.

## Protocolo

O mesmo da [EXEC-008](../008-fase-4b-pausa/plan.md), com estas regras **novas e obrigatórias**, por causa do atraso da EXEC-008:

1. **Workers não escrevem nem rodam testes com harness real** (Claude, Codex, `agy`, Cursor). A validação real é do lead. Os testes usam harness falso.
2. **Se o mesmo teste falhar 3 vezes seguidas, pare,** registre o problema em `blockers` e passe para a próxima tarefa. Não fique repetindo.
3. Todo `octryx.toml` criado em teste usa `[notify] command = []`: nada de notificações reais no macOS.
4. Todo teste com processo externo tem timeout explícito; em testes tokio, subprocessos são assíncronos.
5. O lead confere o andamento a cada 15 min e encerra o worker que estiver parado ou em laço.

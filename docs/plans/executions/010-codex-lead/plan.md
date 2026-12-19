# EXEC-010 — Codex como lead e endurecimento pós-v1

> Primeira execução depois da v1. Fecha a maior lacuna de segurança que sobrou: o **Codex como lead** roda sem sandbox e sem nenhum guardrail do Octryx, porque o Codex não tem hook de pré-execução. Também resolve a pausa que espera o prazo inteiro quando o agente é Codex e deixa a documentação do modelo de segurança por harness. Um único worker implementa; o lead (Claude Code) orquestra, revisa e faz a validação real.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-010` |
| Lead | Claude Code, checkout principal, branch `exec/010-codex-lead` |
| Worker `worker-a` | Agente escolhido pelo humano (ex.: agy, Cursor/Grok ou Codex), worktree `../octryx-wt-010`, branch `exec/010-a` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |
| Prompt do worker | [`prompt.md`](prompt.md) |

**Critério de saída**

| # | Critério | Quem prova |
| --- | --- | --- |
| X1 | `octryx codex` sobe o lead com `-s workspace-write` (padrão), com o diretório git como raiz gravável; `[policy] codex_lead_sandbox` permite `read-only` ou `none`; flag de sandbox explícita do usuário nunca é sobrescrita | testes de plano (worker) + processo real (lead) |
| X2 | Codex lead real: escrita fora do workspace é bloqueada pelo sandbox; tools MCP do Octryx (`/status`, `/dispatch`) funcionam; `git commit` no checkout funciona | lead |
| X3 | Pausa com agente que grava `.octryx/handoff.md` e fica ocioso **sem** chamar `handoff_done` termina bem antes do `grace_seconds`, com o handoff no manifesto | teste com harness falso (worker) + Codex worker real (lead) |
| X4 | `octryx` chamado de dentro do sandbox do Codex, com o socket bloqueado, mostra mensagem clara apontando para as tools MCP | teste unitário (worker) + real (lead) |
| X5 | README e arquitetura descrevem os guardrails de cada harness e os limites; relatório da execução | lead revisa |

## Modo de execução

1. O lead cria a branch de integração `exec/010-codex-lead` com este plano e o worktree do worker em `../octryx-wt-010` (branch `exec/010-a`).
2. O humano entrega o [`prompt.md`](prompt.md) ao agente escolhido, rodando dentro do worktree. Auto-aprovação do agente só se o humano autorizar (como nas EXEC-008/009).
3. O worker faz A1 → A2 → A3, um commit por tarefa, e registra tudo no `status.yml`.
4. O lead confere o andamento a cada 15 min, revisa cada entrega (`APPROVED` ou `CHANGES_REQUESTED` com itens), faz o merge na branch de integração e executa a validação real (V1–V4 do `tasks.md`).
5. No fim: merge na `main` local. **Sem push** (não há remoto; só se o humano pedir).

## Protocolo

O mesmo da [EXEC-009](../009-v1-final/plan.md), com estas regras obrigatórias:

1. **Workers não escrevem nem rodam testes com harness real** (Claude, Codex, `agy`, Cursor). A validação real é do lead. Os testes usam harness falso (`pty-generic` com script).
2. **Se o mesmo teste falhar 3 vezes seguidas, pare,** registre em `blockers` e siga para a próxima tarefa.
3. Todo `octryx.toml` criado em teste usa `[notify] command = []`.
4. Todo teste com processo externo tem timeout explícito; em testes tokio, subprocessos são assíncronos. `octryxd` de teste sempre com `--data-dir` temporário e curto (o caminho do socket tem limite de 103 bytes).
5. O lead encerra o worker que estiver parado ou em laço e assume a tarefa.

## Regras de segurança (o worker roda com permissões amplas)

- Trabalhar só no worktree `../octryx-wt-010`; fora dele, apenas: ler/editar o `status.yml` compartilhado (caminho absoluto), ler os arquivos citados e usar diretórios temporários para testes.
- Nunca alterar configurações globais (`~/.claude/`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, arquivos rc do shell) nem instalar nada globalmente.
- Nunca `push`, `merge`, `rebase`, `reset --hard`, `clean -fd`, nem trocar de branch. Nenhum teste executa de verdade um comando destrutivo nem cria commits fora de repositórios temporários.
- Não adicionar dependências nem alterar o `Cargo.lock`. Nesta execução **os arquivos de contrato podem ser alterados**, apenas no que o `tasks.md` especifica (M1).
- Dados pessoais: caminhos fictícios usam `example`; `scripts/check-sensitive.sh` antes de cada commit.

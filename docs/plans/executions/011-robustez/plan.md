# EXEC-011 — Robustez e manutenção pós-v1

> Execução curta, para deixar a base firme antes das entregas grandes (sandbox de SO e app desktop). Fecha as pendências da trilha "Robustez e manutenção" do roadmap e os achados das validações reais da EXEC-010:
> - o humano passa a conseguir reabrir uma task travada;
> - a confiança de pasta gravada nas configs globais é limpa mesmo depois de uma queda do daemon;
> - os testes intermitentes são corrigidos;
> - o código legado é removido;
> - o driver de validação real passa a ficar versionado.
>
> O lead revalida as versões atuais dos harnesses. Um único worker implementa; o lead (Claude Code) orquestra, revisa e faz a validação real.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-011` |
| Lead | Claude Code, checkout principal, branch `exec/011-robustez` |
| Worker `worker-a` | Codex (`codex --yolo`, iniciado pelo humano), worktree `../octryx-wt-011`, branch `exec/011-a` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |
| Prompt do worker | [`prompt.md`](prompt.md) |

**Critério de saída**

| # | Critério | Quem prova |
| --- | --- | --- |
| X1 | O humano reabre uma task `ESCALATED` ou `BLOCKED` pela CLI. A task volta a `IN_PROGRESS` numa época nova dos guardrails. O worker vivo recebe a instrução do runtime. Uma sessão de agente não consegue reabrir. | testes (worker) + run real (lead) |
| X2 | Depois de `kill -9` no daemon, a confiança de pasta que o Octryx gravou em config global é removida quando o daemon volta. | testes com config temporária (worker) + Codex real com `shasum` (lead) |
| X3 | Os dois testes intermitentes conhecidos passam 30 vezes seguidas. A suíte não tem warnings de build. | worker + lead |
| X4 | Codex, Claude Code e `agy` nas versões instaladas foram revalidados com prompts mínimos e as versões testadas no código foram atualizadas. | lead |
| X5 | O driver de validação real está versionado em `scripts/real/`, e a pausa e a retomada reais rodam por um script repetível. | worker (driver) + lead (script real) |

## Modo de execução

1. O lead cria a branch de integração `exec/011-robustez` com este plano e o worktree do worker em `../octryx-wt-011` (branch `exec/011-a`).
2. O humano cola o [`prompt.md`](prompt.md) no Codex aberto no terminal (`codex --yolo`).
3. O worker faz as tarefas A1 a A5 na ordem, um commit por tarefa, e registra tudo no `status.yml`.
4. O lead revisa cada entrega (`APPROVED` ou `CHANGES_REQUESTED`), faz o merge na branch de integração e executa as tarefas e validações do lead (L1–L3).
5. No fim, o lead faz o merge na `main` local. **Sem push.**

## Protocolo

O mesmo da [EXEC-010](../010-codex-lead/plan.md), com estas regras obrigatórias:

1. **Os workers não escrevem nem rodam testes com harness real** (Claude, Codex, `agy`, Cursor). A validação real é do lead. Os testes usam harness falso (adapter real com `command` apontando para um script, ou `pty-generic`).
2. **Se o mesmo teste falhar 3 vezes seguidas, o worker para,** registra em `blockers` e segue para a próxima tarefa.
3. Todo `octryx.toml` criado em teste usa `[notify] command = []`.
4. Todo teste com processo externo tem timeout explícito. Em testes tokio, subprocessos são assíncronos. O `octryxd` de teste roda sempre com `--data-dir` temporário e curto, porque o caminho do socket tem limite de 103 bytes.
5. Rode `scripts/check.sh > log; rc=$?` e só commite com `rc=0`. Não use pipe com `tail` antes de conferir o rc.

## Regras de segurança (o worker roda com permissões amplas)

- Trabalhar só no worktree `../octryx-wt-011`. Fora dele, o worker pode apenas:
  - ler e editar o `status.yml` compartilhado, pelo caminho absoluto;
  - ler os arquivos citados;
  - usar diretórios temporários para testes.
- **Nunca alterar configurações globais** (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, arquivos rc do shell) nem instalar nada globalmente.
  - Atenção especial na TASK-A2: os testes de limpeza de confiança usam **arquivo de config temporário** (`HOME` ou caminho injetado). Nenhum teste pode abrir o arquivo real.
- Nunca `push`, `merge`, `rebase`, `reset --hard` ou `clean -fd`, nem trocar de branch. Nenhum teste executa de verdade um comando destrutivo nem cria commits fora de repositórios temporários.
- Dependências e `Cargo.lock`:
  - Não adicionar dependências Rust.
  - Só a TASK-A4 pode remover as dependências `tracing` não usadas, o que muda o `Cargo.lock`.
  - Nenhuma tarefa altera o `Cargo.toml` da raiz.
- O contrato (`octryx-core`) só pode ser alterado no que o `tasks.md` especifica.
- Dados pessoais: caminhos fictícios usam `example`. Rodar `scripts/check-sensitive.sh` antes de cada commit.

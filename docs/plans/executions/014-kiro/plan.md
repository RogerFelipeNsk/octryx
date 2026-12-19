# EXEC-014 — Adapter do Kiro CLI e melhorias do Codex e do agy

> Põe o Kiro CLI (`kiro-cli` 3.8) como harness de primeira classe — lead, worker e revisor —, com estado por hooks, `[policy]` pelo hook de pré-execução, MCP do Octryx por sessão e sandbox de SO. Também fecha os achados do Codex e do `agy` deixados pela EXEC-013.
>
> Um worker Codex (`gpt-6-luna`, `codex exec`) implementa uma tarefa por rodada. O lead (Claude Code) revisa, roda a suíte fora do sandbox, commita e valida com os harnesses reais.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-014` |
| Lead | Claude Code, checkout principal, branch `exec/014-kiro` |
| Worker `worker-a` | Codex `gpt-6-luna` (`codex exec -s workspace-write`), worktree `../octryx-wt-014`, branch `exec/014-a` |
| Estado único | `status.yml` no checkout principal (mantido pelo lead) |
| Tarefas | [`tasks.md`](tasks.md) |
| Prompt do worker | [`prompt.md`](prompt.md) |

**Critério de saída**

| # | Critério | Quem prova |
| --- | --- | --- |
| X1 | Kiro como **worker** no sandbox de SO: commit na própria branch, tools MCP do Octryx, estado Busy/Idle pelos hooks, `[policy]` aplicado no `preToolUse` (`deny` bloqueia, `ask` passa pela fila). | testes com harness falso (worker) + Kiro real (lead) |
| X2 | Kiro como **lead** (`octryx kiro`): cria task, sobe worker e chega a `APPROVED`; pausa e retomada nativa (`--resume-id`). | testes (worker) + ciclo real (lead) |
| X3 | Kiro como **revisor oneshot** só leitura, com veredito no schema. | testes (worker) + ciclo real (lead) |
| X4 | Nada do Kiro grava na config global do usuário: agente, hooks e MCP ficam num arquivo da sessão no worktree; confiança só para o lançamento (`--trust-workspace`). | testes (worker) + conferência real (lead) |
| X5 | `agy` vê as tools MCP do Octryx; o sandbox de terminal do `agy` não atrapalha dentro do de SO. | validação real (lead) |
| X6 | Worker Codex no sandbox de SO nunca fica parado esperando aprovação; versões testadas atualizadas; limite do `[policy]` no Codex documentado. | testes (worker) + ciclo real (lead) |

## Modo de execução

Igual à [EXEC-013](../013-sandbox/plan.md):
- o worker não commita, faz uma tarefa por rodada e para;
- o lead roda `scripts/check.sh` fora do sandbox, revisa, commita e manda seguir;
- no fim, merge na `main` local, **sem push**.

## Protocolo

1. **O worker não escreve nem roda testes com harness real** (`kiro-cli`, `codex`, `claude`, `agy`, `cursor-agent`). Os testes usam scripts falsos no lugar do `kiro-cli`, que gravam o que receberam e disparam os hooks com o JSON medido pelo lead (no `tasks.md`).
2. Dentro do sandbox do Codex, `sandbox-exec` aninhado é recusado e os dois testes de ancestralidade da D30 falham. O worker registra quais testes não pôde rodar; o lead roda a suíte fora.
3. **Se o mesmo teste falhar 3 vezes seguidas, o worker para** e registra.
4. Todo `octryx.toml` de teste usa `[notify] command = []`. Todo teste com processo externo tem timeout. O `data_dir` de teste é temporário e curto. O daemon de teste é encerrado pelo pid.

## Regras de segurança

- Trabalhar só no worktree `../octryx-wt-014`. Fora dele, só pastas temporárias.
- **Nunca alterar configurações globais** (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.grok/`, `~/.kiro/`, `~/Library/Application Support/kiro-cli/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instalar nada.
- O adapter do Kiro **nunca** grava em `~/.kiro/`. Tudo da sessão vai para o worktree e sai no fim.
- Nunca confirmar modal de atualização, de login ou de migração de versão de harness (Esc ou opção de linha de comando).
- Nunca `push`, `merge`, `rebase`, `reset --hard`, `clean -fd`, nem trocar de branch.
- Sem dependências novas; não alterar o `Cargo.toml` da raiz nem o `Cargo.lock`.
- O contrato (`octryx-core`) só muda no que o `tasks.md` especifica.
- Caminhos fictícios usam `example`. `scripts/check-sensitive.sh` antes de cada commit (o lead roda).

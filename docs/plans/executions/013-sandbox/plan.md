# EXEC-013 — Sandbox de SO nos workers

> Fecha a maior lacuna de segurança que sobra (§19, "Sandbox de SO nos workers"). Hoje só o Codex roda com sandbox de SO; Claude Code, `agy` e o Cursor dependem das regras do próprio harness, das regex de `[policy]` (contornáveis) e da guarda de git. Esta execução isola com o sandbox do macOS (`sandbox-exec`):
> - o processo de **todo worker**, qualquer que seja o harness;
> - o revisor oneshot;
> - os checks que rodam no worktree.
>
> Um worker Codex (`gpt-6-luna`, `codex exec`) implementa, uma tarefa por rodada. O lead (Claude Code) revisa, roda a suíte fora do sandbox, commita e valida com os quatro harnesses reais.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-013` |
| Lead | Claude Code, checkout principal, branch `exec/013-sandbox` |
| Worker `worker-a` | Codex `gpt-6-luna` (`codex exec -s workspace-write`), worktree `../octryx-wt-013`, branch `exec/013-a` |
| Estado único | `status.yml` no checkout principal (mantido pelo lead) |
| Tarefas | [`tasks.md`](tasks.md) |
| Prompt do worker | [`prompt.md`](prompt.md) |

**Critério de saída**

| # | Critério | Quem prova |
| --- | --- | --- |
| X1 | Worker de qualquer harness roda dentro do `sandbox-exec`. Ele grava no worktree e commita na própria branch. Não grava fora das raízes permitidas: `HOME`, outros repositórios, o `data_dir` do Octryx, as configs de comportamento do harness e as outras branches. | testes com `sandbox-exec` real e harness falso (worker) + Claude, Codex, `agy` e Cursor reais (lead) |
| X2 | O revisor oneshot e os checks também rodam no sandbox: o revisor sem gravar no worktree, os checks gravando só no worktree e nas pastas temporárias. | testes (worker) + ciclo real até `APPROVED` (lead) |
| X3 | Config: `[policy] worker_sandbox` (`auto`, `os`, `none`) e raízes extras por perfil. `octryx sessions` e o evento `spawned` mostram o sandbox aplicado. O `doctor` confere o `sandbox-exec`. | testes (worker) |
| X4 | As tools MCP, os hooks do Octryx e a entrega de mensagens continuam funcionando com o worker no sandbox. | testes (worker) + validação real (lead) |

## Modo de execução

Igual à [EXEC-012](../012-achados/plan.md):
- o worker não commita, faz uma tarefa por rodada e para;
- o lead roda `scripts/check.sh` fora do sandbox, revisa, commita e manda seguir;
- no fim, merge na `main` local, **sem push**.

## Protocolo

1. **O worker não escreve nem roda testes com harness real.** O `sandbox-exec` não é harness: os testes **devem** usar o `sandbox-exec` real do macOS com um harness falso (script). No Linux esses testes não rodam. Use `#[cfg(target_os = "macos")]`, que é decisão de plataforma, não de ambiente. Nenhum teste se desliga ao detectar o sandbox do Codex.
2. Dentro do sandbox do Codex, `sandbox-exec` aninhado pode ser recusado, e os dois testes de ancestralidade da D30 falham. O worker registra quais testes não pôde rodar, e o lead roda a suíte fora do sandbox.
3. **Se o mesmo teste falhar 3 vezes seguidas, o worker para** e registra.
4. Todo `octryx.toml` de teste usa `[notify] command = []`. Todo teste com processo externo tem timeout. O `data_dir` de teste é temporário e curto. O daemon de teste é encerrado pelo pid.

## Regras de segurança

- Trabalhar só no worktree `../octryx-wt-013`. Fora dele, só pastas temporárias.
- **Nunca alterar configurações globais** (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.grok/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instalar nada.
- Os testes do sandbox provam a negação de escrita **só em pastas temporárias criadas pelo teste**, que fazem o papel de `HOME` falso, de "outro repositório" e de `data_dir`. Nenhum teste tenta gravar no `HOME` real, nem para provar que é negado.
- Nunca `push`, `merge`, `rebase`, `reset --hard`, `clean -fd`, nem trocar de branch.
- Sem dependências novas; não alterar o `Cargo.toml` da raiz nem o `Cargo.lock`.
- O contrato (`octryx-core`) só muda no que o `tasks.md` especifica.
- Caminhos fictícios usam `example`. `scripts/check-sensitive.sh` antes de cada commit (o lead roda).

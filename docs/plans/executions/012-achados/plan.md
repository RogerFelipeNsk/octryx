# EXEC-012 — Achados das validações reais

> Execução curta. Fecha os achados das validações reais da EXEC-010 e da EXEC-011, listados em [`architecture.md`](../../../architecture.md) §19, "Achados das validações reais":
> - o Octryx avisa quando um hook global do usuário quebra uma sessão;
> - o `octryx doctor` diagnostica o ambiente antes de uma run;
> - o modal de confiança de pasta não reaparece a cada retomada do lead;
> - a tool `status` informa a run do agente.
>
> Um único worker (Codex, `gpt-6-luna`, via `codex exec` conduzido pelo lead) implementa. O lead (Claude Code) revisa, roda a suíte fora do sandbox e faz a validação real.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-012` |
| Lead | Claude Code, checkout principal, branch `exec/012-achados` |
| Worker `worker-a` | Codex `gpt-6-luna` (`codex exec -s workspace-write`), worktree `../octryx-wt-012`, branch `exec/012-a` |
| Estado único | `status.yml` no checkout principal |
| Tarefas | [`tasks.md`](tasks.md) |
| Prompt do worker | [`prompt.md`](prompt.md) |

**Critério de saída**

| # | Critério | Quem prova |
| --- | --- | --- |
| X1 | Uma sessão com a tela de hook quebrado (`Blocked by hook`, `Hook failed`) gera um aviso durável, aparece em `octryx sessions` e notifica o humano. | testes com a tela real gravada (worker) + lead |
| X2 | `octryx doctor` aponta versões fora da testada, binários duplicados no PATH dos hooks globais, `[notify]` quebrado, socket e `data_dir`. Roda com e sem daemon. Nunca grava nas configs globais. | testes com `HOME` e `PATH` falsos (worker) + máquina real (lead) |
| X3 | Com o lead Codex em diretório não gerenciado, o modal de confiança aparece uma vez por run, não a cada retomada. Depois do `end`, a confiança some da config global. | testes com config temporária (worker) + Codex real (lead) |
| X4 | A tool `status` devolve o `run_id` do agente. | testes (worker) |

## Modo de execução

1. O lead cria a branch de integração `exec/012-achados` com este plano e o worktree do worker em `../octryx-wt-012` (branch `exec/012-a`).
2. O lead inicia o worker com `codex exec -m gpt-6-luna -s workspace-write`, com o `.git` comum e a pasta desta execução como raízes graváveis, e o conduz com `codex exec resume`.
3. O worker faz as tarefas B1 a B4 na ordem. Se o sandbox impedir o commit, ele lista os arquivos da tarefa e o lead commita, um commit por tarefa, depois de rodar `scripts/check.sh` fora do sandbox.
4. O lead revisa cada entrega (`APPROVED` ou `CHANGES_REQUESTED`), faz o merge na branch de integração e executa as validações do lead (L1–L3).
5. No fim, o lead faz o merge na `main` local. **Sem push.**

## Protocolo

O mesmo da [EXEC-011](../011-robustez/plan.md), com estas regras obrigatórias:

1. **O worker não escreve nem roda testes com harness real** (Claude, Codex, `agy`, Cursor). A validação real é do lead.
2. **Se o mesmo teste falhar 3 vezes seguidas, o worker para,** registra em `blockers` e segue para a próxima tarefa.
3. Todo `octryx.toml` criado em teste usa `[notify] command = []`, exceto o teste do `doctor` que confere um `[notify]` quebrado, que aponta para um caminho inexistente em pasta temporária.
4. Todo teste com processo externo tem timeout explícito. O `octryxd` de teste roda com `--data-dir` temporário e curto (socket até 103 bytes) e é encerrado pelo pid no fim.
5. Dentro do sandbox do Codex, dois testes de identificação do chamador (D30) falham por não enxergarem processos. É esperado: o worker registra e segue; o lead roda a suíte fora do sandbox. **Nenhum teste pode se desligar sozinho ao detectar o sandbox.**

## Regras de segurança

- Trabalhar só no worktree `../octryx-wt-012`. Fora dele, o worker só pode editar o `status.yml` desta execução e usar pastas temporárias.
- **Nunca alterar configurações globais** (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instalar nada globalmente.
- **`octryx doctor` só lê.** Ele lê as configs globais para listar hooks, mas nunca grava nelas. Os testes do `doctor` usam `HOME` e `PATH` temporários e nunca leem os arquivos reais do usuário.
- Nunca `push`, `merge`, `rebase`, `reset --hard` ou `clean -fd`, nem trocar de branch.
- Não adicionar dependências Rust, não alterar o `Cargo.toml` da raiz nem o `Cargo.lock`.
- O contrato (`octryx-core`) só muda no que o `tasks.md` especifica.
- Dados pessoais: caminhos fictícios usam `example`. Rodar `scripts/check-sensitive.sh` antes de cada commit.

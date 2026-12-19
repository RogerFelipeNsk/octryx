# EXEC-015 — Linux: suíte portável e sandbox Landlock

> O Octryx passa a rodar no Linux com o mesmo modelo de proteção do macOS: workers, revisor oneshot e checks entram num sandbox Landlock gerado do mesmo `SandboxSpec` do Seatbelt. Plano em [`plans/executions/015-linux/`](../plans/executions/015-linux/plan.md). Concluída em 2026-12-19.

Um worker Codex (`gpt-6-luna`, `codex exec -s workspace-write`) implementou uma tarefa por rodada, conduzido pelo lead por `codex exec resume`. O worker não consegue rodar código Linux; o lead rodou a suíte no macOS e num container Linux a cada rodada, revisou e commitou.

## Tarefas

| Tarefa | Commit | Rodadas | Resultado |
| --- | --- | --- | --- |
| L1 — Suíte no Linux (lead) | `3d7e535` | — | `scripts/linux/check.sh` roda fmt, clippy e testes num container Debian. `kill` do grupo de processos na forma POSIX (`kill -s KILL -- -<pgid>`); testes só de macOS marcados; `PATH` no teste de `setsid`. |
| X1 — Regras Landlock | `e7a2115` | 2 + ajuste do lead | `LandlockRules` (`read`, `write_dirs`, `write_files`) a partir do `SandboxSpec`; negações viram cobertura; gitdir comum negado no worker com git gerenciado e só o conjunto da branch reaberto. |
| X2 — Lançador | `c2db1ea` | 1 + ajustes do lead | `octryx-sandbox --rules <json> -- <prog>`: valida, exige ABI 2, cria os `write_dirs`, aplica e faz `exec`; erro sai com 70. Teste de attach do PTY determinístico. |
| X3 — Daemon | `55985f9` | 2 + testes do lead | Seleção por plataforma, regras em `data_dir/sandbox/<tag>.json` (0600), pastas de ref criadas antes, checks e revisor embrulhados, `doctor` com `octryx-sandbox --probe`. |
| X4 — Documentação (lead) | este commit | — | README (plataformas, guardrails, seção Landlock, desenvolvimento), D37, roadmap. |

Correções do lead na revisão:

- **X1.**
  - **Bug de segurança.** O gitdir comum não era negado: com o repositório sob `/tmp`, que é raiz gravável, o `.git` inteiro ficava liberado ao worker. A rodada 2 nega o gitdir e reabre só objetos, metadados do worktree e a pasta de refs da branch.
  - **Teste.** A asserção exigia o gitdir literal na lista de escrita; no Linux ele vem coberto por `/tmp`. Passou a aceitar ancestral.
- **X2.**
  - **Desvio aceito.** O workspace proíbe `unsafe`, então `landlock_abi()` usa a API segura do crate e informa só se a ABI 2 existe, sem o número exato.
  - **Ambiente.** O container rodava sem `init`; processos mortos viravam zumbis e 8 testes de órfãos falhavam. `check.sh` passou a usar `--init`.
- **X3.**
  - **Dependência.** O worker fez o CLI depender do crate `octryxd` só para o `doctor`. Trocado por `octryx-sandbox --probe`.
  - **Mensagem.** Com `worker_sandbox=os` e lançador ausente, o erro dizia que "auto seguiu sem sandbox".
  - **Testes.** O worker não escreveu os testes de integração em duas rodadas seguidas. O lead escreveu `crates/octryxd/tests/landlock_worker_tests.rs` e conferiu que ele falha com o sandbox desligado ("escreveu fora do worktree").

## Validações do lead

Ambiente: container `rust:1.100-bookworm` (Debian 12, git 2.39.5) no Docker Desktop, kernel 7.0.14-linuxkit, Landlock ABI 8, sem privilégios.

| Validação | Resultado |
| --- | --- |
| Suíte Linux completa (`scripts/linux/check.sh`) | 391/0 após o rebase sobre a `main`; fmt e clippy limpos. |
| Suíte macOS | 394/0. |
| Lançador (`landlock_tests`) | Escrita só na pasta liberada, leitura negada fora do conjunto, `write_dirs` criado, JSON inválido sai com 70 sem rodar o programa, argumentos e código de saída preservados, `--probe`. |
| Worker real sob Landlock (`landlock_worker_tests`) | Commit na própria branch, hook e MCP do Octryx funcionando; negadas as escritas fora do worktree, em outro worktree, no banco do daemon, nas próprias regras, em `refs/heads/main`, `.git/hooks` e `.git/config`; `main` intacta; regras com modo 0600. |
| Testes ponta a ponta do CLI | Com `worker_sandbox=auto`, os workers falsos já rodam como `linux-landlock`. |

## Achados

- **Docker Desktop e Landlock.** As pastas do macOS montadas no container (`fakeowner`) não funcionam com Landlock: mesmo uma regra de leitura em `/` nega a leitura. Em `ext4` e overlay a mesma regra funciona. `check.sh` monta a árvore só leitura e copia para o disco do container. Numa máquina Linux de verdade isso não ocorre.
- **Espaço em disco.** O volume de cache do container (`octryx-linux-target`) chegou a 15,6 GB e lotou a VM do Docker. O lead apagou só esse volume.

## Limites aceitos (D37)

- O perfil SBPL do macOS usa regex; o Landlock não tem equivalente.
- Refs liberadas por pasta: `octryx/worker-a` libera os outros `octryx/*`, e uma branch sem `/` libera `refs/heads` inteiro.
- Sem novas entradas de topo em pastas que contêm caminho negado (a cobertura lista os irmãos no início da sessão).
- `.git/packed-refs.lock` negado: o Git 2.47 avisa, o commit passa.

## Pendências

- **Harnesses reais no Linux.** Claude, Codex, agy e Kiro não foram rodados no Linux; a validação real (worker no sandbox, ciclo, pausa) precisa de uma máquina Linux com os harnesses autenticados.
- **Sandbox próprio dos harnesses.** O ajuste de D35 (Codex com `danger-full-access`, agy sem sandbox de terminal) também vale no Linux. Landlock aninha, então ele poderia ser revisto lá.

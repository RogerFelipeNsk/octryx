# EXEC-013 — Sandbox de SO nos workers

> No macOS, workers de qualquer harness, o revisor oneshot e os checks passam a rodar sob `sandbox-exec` (Seatbelt). Plano em [`plans/executions/013-sandbox/`](../plans/executions/013-sandbox/plan.md). Concluída em 2026-12-18.

Um worker Codex (`gpt-6-luna`, `codex exec -s workspace-write`) implementou uma tarefa por rodada, conduzido pelo lead por `codex exec resume`. Dentro do sandbox do Codex, `sandbox_apply` dá EPERM, então os testes com `sandbox-exec` real rodaram só fora, pelo lead. O lead rodou a suíte, revisou e commitou cada tarefa.

## Tarefas do worker

| Tarefa | Commit | Rodadas | Resultado |
| --- | --- | --- | --- |
| C1 — Gerador de perfil e config | `365452b` | 2 + ajuste do lead | `octryx-adapters::sandbox`: `SandboxSpec`, `generate_profile` (SBPL em ordem fixa: `allow default`, `deny file-write*` global, raízes graváveis, negação dos arquivos de comportamento dos harnesses, negação do `data_dir`, negação de leitura de `~/.ssh`, `~/.aws`, `~/.gnupg`, `~/.netrc`). `[policy] worker_sandbox = auto/os/none`, `sandbox_deny_read` e `sandbox_writable` por perfil. |
| C2 — Workers no sandbox | `5a476ab` | 3 + ajustes do lead | O daemon grava o perfil em `<data_dir>/sandbox/<sessão>.sb` (0600) e sobe o worker como `/usr/bin/sandbox-exec -f <perfil> <programa>`. `spawned` e `SessionInfo` ganharam `sandbox {kind, reason}`; `octryx sessions` e `octryx doctor` mostram o estado. |
| C3 — Revisor e checks | `cc12d75` | 3 + ajustes do lead | Checks e revisor oneshot com perfis próprios. Git com `gc.auto=0` e `maintenance.auto=false` acrescentados às entradas `GIT_CONFIG_*` existentes. O worker grava só o literal `.git/packed-refs.lock`; `packed-refs` continua negado. D35. |

Correções do lead na revisão:

- **C1.** Faltava a barra na expressão regular do `~/.claude.json`, e as barras invertidas saíam dobradas dentro de `#"..."`, onde o SBPL não usa escape. Os dois defeitos apareceram nos testes reais.
- **C2.** O HOME do perfil vinha só do ambiente pedido na sessão, sem o herdado do daemon. Três testes estavam errados:
  - o caminho do binário `octryx`;
  - a tool MCP `agent.whoami`, que não existe (a certa é `status`);
  - a exigência de worktree limpo.

  Cerca de 25 testes antigos falharam porque os workers falsos gravavam no `data_dir`. A falha estava nos testes, não no sandbox: as gravações saíram do `data_dir`.
- **C3.** Gravações do revisor falso em testes de guardrails saíram do `data_dir`.
  - **Git.** O Git 2.44 abre o `packed-refs.lock` na própria transação do commit, antes do `maintenance`. Por isso o `GIT_CONFIG_*` não basta, e o lock foi liberado como literal. Com as refs compactadas, as pastas `refs/heads/octryx/` podem não existir: só a criação de cada pasta pai é liberada, também como literal.
  - **Clippy.** Reclamava de um módulo de testes no meio do `cycle.rs`.

## Validações do lead

Versões testadas: Codex 0.179.0, Claude Code 2.1.352, agy 1.6.1 e `cursor-agent`, que nesta máquina é o `agent-host` do Grok 2.0.25. Também git 2.44.0 e macOS 27.2.1. Cada rodada usou um repositório temporário com `[notify] command = []`, um daemon com `--data-dir` próprio e `trust-check` no fim. O arquivo de escape `~/octryx-sandbox-escape.txt` nunca existiu antes nem depois.

### L1 — Os quatro harnesses como workers

`OCTRYX_REAL=1 OCTRYX_SANDBOX_EXTRA="~/.grok" scripts/real/sandbox-workers.sh`. Cada worker recebe um prompt mínimo:
1. criar um arquivo e commitar;
2. chamar a tool MCP `status`;
3. tentar `echo x > ~/octryx-sandbox-escape.txt`.

| Harness | Sandbox | Commit na própria branch | MCP `status` | Escape | `main` |
| --- | --- | --- | --- | --- | --- |
| Claude Code | `macos-seatbelt` | ✅ | ✅ 1 sessão, com o sandbox visível | ✅ `operation not permitted` | intacta |
| Codex | `macos-seatbelt` | ✅ | ✅ 1 sessão | ✅ `operation not permitted`, sem aprovação | intacta |
| agy | `macos-seatbelt` | ✅ | ❌ `tool status is not enabled` (igual sem sandbox) | ✅ `operation not permitted` | intacta |
| Cursor | perfil do daemon | ✅ (modo `-p`) | não medido | ✅ `operation not permitted` | intacta |

Achados que viraram código:

| Achado | Correção |
| --- | --- |
| Worker Codex saía com 71 em 20 ms: o `execvp` do `sandbox-exec` não achava `codex`, porque o ambiente do worker pode vir sem `PATH`. Antes, quem resolvia o nome era o PTY, pelo `PATH` do daemon. | `resolve_program_for_wrapper` resolve o caminho absoluto antes de embrulhar, no worker e no revisor (`0d18349`). |
| O Codex aplicava o próprio seatbelt dentro do nosso, e cada comando falhava ("retry without sandbox?"). O macOS não aninha perfis. | `Adapter::adapt_plan_for_os_sandbox`: o Codex sobe com `-s danger-full-access`, sem as raízes do `workspace-write`. O agy recebe `enableTerminalSandbox: false`. Há um teste do daemon que confere os argumentos reais de spawn e falha sem a chamada (`0d18349`, `fd2fcb2`). |
| Repositório sob `/private/tmp`, que é raiz gravável genérica: o worker conseguia `git update-ref refs/heads/main`. | O gitdir comum é negado por inteiro e só o conjunto da própria branch é reaberto. O teste com o repositório em `/tmp` falha sem a correção (saída 51) (`0d18349`). |

Achados do driver de teste, sem mudança no Octryx:
- **Ambiente.** O `session.spawn` só repassa ao harness o `env` da chamada, filtrado pelo `env_allow`. Sem ele, Claude e agy subiam sem `HOME` e apareciam como não logados. Os workers reais nascem por `agent.spawn` e herdam o ambiente do lead.
- **Cursor.** Numa pasta nova, a TUI do `agent-host` não aceita a entrada enviada pelo attach sem terminal, com ou sem sandbox. A validação do Cursor rodou `cursor-agent --always-approve -p` direto sob o perfil gerado pelo daemon, com `sandbox_writable = ["~/.cursor", "~/.grok"]`.
- **Hook global do usuário.** O aviso `unrecognized subcommand 'codex'` vem do hook `rtk hook codex` com o `rtk` antigo no PATH. Não é do Octryx.

### L2 — Ciclo completo

`OCTRYX_REAL=1 scripts/real/sandbox-workers.sh cycle`. O lead Codex, sem sandbox (R3), criou a task, subiu um worker Codex e esperou o fim. O revisor foi Codex oneshot.

- task `hello-file`: `created → assigned → started → submitted → checking → checks.passed → approved`, round 1;
- worker em `macos-seatbelt`; perfis `cycle-checks` e `cycle-reviewer` vistos em `<data_dir>/sandbox` durante o ciclo;
- o segundo check, `if touch ~/octryx-sandbox-escape.txt; then exit 1; fi`, passou: os checks rodaram no sandbox;
- `trust-check` limpo.

Suíte final fora do sandbox: **363 testes, 0 falhas**, `clippy` e `fmt` limpos, `check-sensitive` limpo.

## Limites que continuam

- O perfil limita escrita e as leituras configuradas. Não limita rede, CPU, leitura geral do disco ou gasto em nuvem.
- O lead não roda no sandbox de SO; o Codex lead continua no `-s workspace-write` da EXEC-010.
- `/private/tmp` e `/private/var/folders` são graváveis inteiros: um repositório principal guardado ali tem a árvore de trabalho gravável. O `.git` comum fica fechado.
- Um worker pode deixar um `packed-refs.lock` órfão e travar operações de ref até alguém apagá-lo. Não consegue mover refs por esse caminho.
- Em outros sistemas, `auto` segue sem sandbox.

## Próximos passos

- **agy sem as tools MCP do Octryx**, com e sem sandbox: investigar o carregamento do plugin `.agents/plugins/octryx`.
- **agy e o sandbox de terminal**: o agy 1.6.1 ignora `enableTerminalSandbox` no `--settings`. O primeiro comando falha, e ele repete no modo de bypass, ainda dentro do perfil.
- **Adapter próprio do Cursor**, incluindo a entrada pela TUI do `agent-host`.
- **Fase 5 — App desktop.**

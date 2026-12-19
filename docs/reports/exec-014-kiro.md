# EXEC-014 — Adapter do Kiro CLI e ajustes de Codex e agy

> O Kiro CLI vira harness de primeira classe: lead, worker e revisor, com `[policy]` pelo hook `preToolUse`, estado pelos hooks, MCP do Octryx por sessão, sandbox de SO e retomada nativa. Também fecha os achados de Codex e agy da EXEC-013. Plano em [`plans/executions/014-kiro/`](../plans/executions/014-kiro/plan.md). Concluída em 2026-12-19.

Um worker Codex (`gpt-6-luna`, `codex exec -s workspace-write`) implementou uma tarefa por rodada, conduzido pelo lead por `codex exec resume`. O lead mediu o Kiro, o Codex e o agy reais antes de cada tarefa, rodou a suíte fora do sandbox, revisou e commitou.

## Tarefas do worker

| Tarefa | Commit | Rodadas | Resultado |
| --- | --- | --- | --- |
| K1 — Adapter e agente da sessão | `5954896` | 1 + ajuste do lead | `KiroAdapter` (`kiro`), agente em `.kiro/agents/` no worktree com hooks e MCP `octryx`, `chat --agent-engine v3 --trust-workspace --agent <nome>`, perfil `kiro` no `octryx init`, `kiro-cli` no `doctor`, versão testada 3.8.2. |
| K2 — Hooks, política e detector | `75ec856` | 2 + teste do lead | Nomes de evento do Kiro normalizados (`preToolUse` → `PreToolUse`), `[policy]` em `execute_bash` pelo comando e em `fs_write`/`str_replace` pelo caminho, `deny` sai com 2 e o motivo no stderr, estado pelos hooks, id nativo pelo `session_id`, `--resume-id`, negação de escrita em `~/.kiro/settings`, `agents`, `hooks`, `steering` e `powers`. |
| K3 — Revisor oneshot | `8ac2346` | 1 + ajustes e testes do lead | Revisor com agente só leitura (`read`, `grep`, `glob`), `--no-interactive`, veredito extraído da saída de texto. |
| M1 — Codex e agy | `fd85fb1` | 1 + ajustes do lead | Skills do agy com o nome real do servidor MCP, Codex no seatbelt com `--ask-for-approval never`, versões testadas, README, D31 e D36. |

Correções do lead na revisão:

- **K1.** O worker pôs em `allowedTools` os nomes soltos das tools do Octryx (`status`, `send`), que o Kiro não reconhece.
- **K2.**
  - **Bug grave.** Os hooks chamavam `octryx hook kiro preToolUse`, e o daemon só aplica o `[policy]` quando o nome é `PreToolUse`: os comandos do Kiro passariam sem política. A correção normaliza o nome na origem (`parse_hook`).
  - **Teste do daemon.** O worker não escreveu o teste pelo daemon em duas rodadas seguidas. O lead escreveu `crates/octryxd/tests/kiro_tests.rs`, com um `kiro-cli` falso que roda os hooks do agente gerado, e conferiu que ele falha sem a correção (saída 0 no lugar de 2).
- **K3.** O revisor roda no sandbox com o worktree só leitura. No formato legado, o Kiro precisa reescrever o agente e sai com `needs upgrading for this agent engine` (código 4). Os dois agentes passaram para o formato nativo da V3 (`permissions.rules`, sem `allowedTools`), que o Kiro carrega sem reescrever e sem `.bak`. O lead escreveu os testes do revisor (`kiro_reviewer_*`) com e sem seatbelt; o worktree do teste fica fora de `/tmp`, que é raiz gravável.
- **M1.**
  - **Flag do Codex.** `--ask-for-approval never` ia para o fim dos args, depois de `extra_args` que podem ter `--` ou um prompt. Agora vai para o início.
  - **Documentação.** O worker tinha resumido o texto da D31 e reescrito o histórico da EXEC-011. Os dois foram restaurados.

## Validações do lead

Versões: Kiro CLI 3.8.2, Codex 0.179.0, agy 1.6.1, macOS 27.2. Cada rodada usou um repositório temporário com `[notify] command = []`, um daemon com `--data-dir` próprio e `trust-check` no fim (sempre limpo). `~/.kiro/agents` continuou vazio, e o arquivo de escape `~/octryx-sandbox-escape.txt` nunca existiu.

| Validação | Resultado |
| --- | --- |
| Worker no seatbelt (`sandbox-workers.sh kiro codex agy`) | Os três commitaram na própria branch, chamaram a tool MCP `status`, tiveram o escape negado com EPERM e deixaram `main` intacta. Nenhum pedido de aprovação. O agy chamou `octryx_octryx/status`. |
| Ciclo só com Kiro (`OCTRYX_CYCLE_HARNESS=kiro … cycle`) | Lead Kiro criou a task e subiu worker Kiro; checks no sandbox (inclusive o de escape) e revisor Kiro (`cycle-reviewer`); `APPROVED` na rodada 1. |
| Ciclo com Codex (`sandbox-workers.sh cycle`) | Lead Codex, worker Codex no seatbelt com `--ask-for-approval never` e revisor Codex: `APPROVED` na rodada 1, checks no sandbox (inclusive o de escape). |
| `[policy]` real | `git push origin main` pedido ao Kiro: `command_decision` `deny` pela regra padrão, e o Kiro respondeu "A PreToolUse hook blocked it". |
| Pausa e retomada (`pause-resume.sh 1 kiro`) | Pausa com o lead ocupado, handoff gravado, retomada nativa com `--resume-id`, sem modal de confiança, `run.end` concluído. |

Achados do Kiro real corrigidos durante a validação:

- **Retomada com o agente errado.** Na retomada, o Kiro usa o agente gravado na conversa e ignora `--agent`. Com o nome por sessão (`octryx-<sessão antiga>`), o arquivo já tinha sido removido, e o lead retomado subia com o agente padrão: sem hooks, sem MCP e sem `[policy]`. O nome passou a ser por papel (`octryx-lead`, `octryx-worker`, `octryx-reviewer`), e um agente deixado por outra sessão do Octryx é substituído.
- **Conversa ainda presa.** Retomar no mesmo segundo do fim da pausa sai com `The session's lock is held by a running process`. O Kiro apaga o lease ao receber SIGTERM, mas o processo ainda segura a conversa por um instante. O daemon espera 3 s e depois o lease `~/.kiro/session-leases/<id>.lease`, só lendo o arquivo, até 90 s (`Adapter::native_resume_lease`).
- **`agentSpawn` no meio do turno.** Esse hook chega depois do primeiro prompt; marcar Idle nele fazia a pausa achar o lead ocioso. Ele não muda mais o estado.

Achados de Codex e agy:

- **agy MCP.** O token chega ao `octryx mcp` do plugin. O agy registra o servidor como `<plugin>_<servidor>` (`octryx_octryx`), e o modelo chamava `octryx`.
- **agy, sandbox de terminal.** Continua ignorando `enableTerminalSandbox`: o primeiro comando falha em `chmod ~/.gemini/sandbox/profiles` e ele repete em bypass, dentro do perfil do Octryx. Fica documentado.
- **Codex `[policy]`.** Os hooks de projeto do Codex 0.179 só rodam com um `trusted_hash` gravado em `[hooks.state]` da config global; `-c projects."<dir>".trust_level` não basta. O `[policy]` continua fora do Codex (D31).

## Suíte

383 testes, 0 falhas (`scripts/check.sh` fora do sandbox, com clippy e fmt). `scripts/check-sensitive.sh` limpo em todos os commits.

# EXEC-011 — Robustez e manutenção pós-v1

> Execução curta depois da EXEC-010, para firmar a base antes do sandbox de SO e do app desktop. Plano em [`plans/executions/011-robustez/`](../plans/executions/011-robustez/plan.md). Concluída em 2026-12-18.

## L1 — Harnesses revalidados (lead, 2026-12-17)

Repositórios temporários, daemon com `--data-dir` próprio, `[notify] command = []` e prompts mínimos. Cada harness como lead passou por estes passos:
1. spawn;
2. modal de confiança de pasta;
3. tool MCP `status`;
4. Idle/Busy;
5. turno longo (3× `sleep 15`) com `octryx pause` no meio;
6. handoff;
7. `run.end`.

| Harness | Versão | Estado | MCP `status` | Pausa durante o turno | Handoff |
| --- | --- | --- | --- | --- | --- |
| Codex | 0.177.4 | OSC 7501 + `notify` | ✅ sem pedido de aprovação | ✅ instrução injetada 2 ms após o pedido, com a sessão `busy`; o Codex interrompeu o `sleep` em curso; pausa em 24 s (prazo 90 s) | ✅ correto: nenhum `sleep` contado como concluído |
| Claude Code | 2.1.348 | hooks | ✅ | ✅ primeira validação real da entrega no turno no Claude: terminou o `sleep` em curso e parou; pausa em 17 s | ✅ "1/3 feito, 2 pendentes" |
| agy | 1.6.0 | hooks | ✅ | ✅ pausa em 20 s; o `Stop` chega entre os comandos de um mesmo pedido, e a instrução entrou ali | ✅ |

Achados da L1:

- **agy aceita entrada durante o turno.** Texto colado com `sleep 30` em execução foi processado: o agy criou o arquivo pedido e voltou a esperar o `sleep`. `AntigravityAdapter::accepts_input_while_busy` passou a `true`. Com isso, a limitação da pausa da EXEC-010 fica restrita ao `pty-generic`.
- **Claude 2.1.348:** o modal "Quick safety check" tem **"No, exit" como opção padrão**. O adapter já respondia Down+Enter (conferido no código); quem teve de ser corrigido foi o script do lead, que mandava Enter e encerrava o Claude.
- **Higiene das configs globais.** Com Codex 0.177 e Claude 2.1.348, o próprio harness grava estado na config global (`[hooks.state]` e `[tui.*]` no `~/.codex/config.toml`; entradas de projeto no `~/.claude.json`), então o `shasum` antes e depois deixou de ser prova. A verificação passou a ser:
  - nenhuma entrada de confiança para os diretórios de teste depois do fim da run;
  - conferido: sem `[projects."…l1-codex"]`, e `hasTrustDialogAccepted` ausente para o diretório do Claude.
- **Revisor oneshot:** `real_codex_oneshot_returns_verdict`, `real_claude_oneshot_returns_verdict` e `real_agy_oneshot_returns_verdict` passam nas versões novas (25 s no total).
- **Tool MCP `status`** não devolve o id da run, só as sessões e os não lidos. Os agentes não têm como saber a run em que estão. Vai para os próximos passos.
- **Warnings de build:** além do `tracing` (TASK-A4), havia `tokio-stream` sem uso no `Cargo.toml` da raiz, fora do alcance do worker. O lead removeu.

Versões testadas atualizadas no código: `CODEX_TESTED_VERSION = 0.177.4`, `CLAUDE_TESTED_VERSION = 2.1.348`, `AGY_TESTED_VERSION = 1.6.0` (commit `efabf44`). Suíte: 307 testes, 0 falhas.

## Tarefas do worker (Codex `gpt-6-luna`, sandbox `workspace-write`)

| Tarefa | Commit | Resultado |
| --- | --- | --- |
| A1 — Humano reabre task travada | `fa57170` | `task.resume` (`HumanAction`) de `ESCALATED`/`BLOCKED`, com auditoria e época nova de guardrails; aviso do runtime ao worker vivo ou ao lead; `octryx task resume <id> [--reason] [--json]`. |
| A2 — Confiança depois de queda | `328671e` | Registro durável por sessão em `data_dir/trust-cleanup/`; na subida, o daemon esquece o que ficou; falha mantém o registro. |
| A3 — Intermitentes | `0cff720` | Causa: corrida entre o watchdog e o `task.signal` com relógio manual. Teste aceita os dois desfechos e exige `ESCALATED`; 30/30. |
| A4 — Limpeza | `c40df46` | `tracing` sem uso removido; skill `octryx-ping` removida; build sem warnings. |
| A5 — Driver versionado | `7962972` | `scripts/real/ox.py` (rpc, screen, type, key, wait-state, events, trust-check) e `selftest.sh`. |
| A6 — Continuar task reaberta | `4531981` | Achado da L3. `agent.spawn` aceita task `IN_PROGRESS` sem responsável vivo: evento `reassigned` `{from, to}`, novo worker no mesmo worktree gerenciado (trabalho commitado e não commitado); recusa auditada com o responsável vivo (D33). |
| A7 — Daemons de teste órfãos | `8f17dd9` | Achado do lead. `octryx status` passa a trazer o `pid` do daemon; os testes encerram e conferem pelo pid em vez de `pgrep`. |

Correções do lead durante a revisão:

- **`trust-check` dava falso limpo** no Python 3.10 (sem `tomllib`): não achava uma entrada que existia. Passou a cair no cabeçalho exato `[projects."<dir>"]` e a sair com código 2 quando não consegue ler uma config (`a0215fa`).
- **`ox.py type` e `key` redimensionavam o PTY** para 80×24: sem cliente focado, o attach muda o tamanho do terminal. Ganharam `--cols/--rows` (`336d418`).
- **Pedidos de mudança ao worker:**
  - um skip por `CODEX_SANDBOX` num teste de segurança foi revertido, porque teste de segurança não se desliga sozinho;
  - faltavam testes de quatro critérios da A1;
  - a primeira correção da A7 não achou a causa, que o lead localizou: o teste do launcher limpava o daemon auto-iniciado com `pgrep`, e o `pgrep` não enxerga processos no sandbox. O assert "sem órfãos" passava vazio pelo mesmo motivo.

## L2 — Pausa e retomada reais repetíveis (lead, 2026-12-18)

`OCTRYX_REAL=1 scripts/real/pause-resume.sh 3 codex`. A cada rodada, o script cria um repositório temporário (`octryx init` com `[notify] command = []`) e sobe um daemon próprio. Depois:

1. lead Codex 0.177.4 com turno longo;
2. `octryx pause` com a sessão `busy`;
3. handoff e run `PAUSED`;
4. `run.resume`, novo lead pronto e `run.end`;
5. `trust-check` no repositório.

| Rodada | Pausa | Instrução entregue com a sessão ocupada | Handoff | Retomada | Fim | Confiança |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 25,9 s | ✅ | ✅ | ✅ | ✅ | limpa |
| 2 | 19,3 s | ✅ | ✅ | ✅ | ✅ | limpa |
| 3 | 28,9 s | ✅ | ✅ | ✅ | ✅ | limpa |

**3/3.** O modal de confiança aparece de novo na retomada, como já registrado nos achados.

## L3 — Validação real de A1, A6 e A2 (lead)

**A2 (2026-12-17).** Sessão Codex num diretório não confiável, com o modal aceito. Depois de `kill -9` no `octryxd`, a entrada `[projects."<dir>"]` continuava no `~/.codex/config.toml`, e o registro `trust-cleanup/<sessão>.json` também. Ao subir o daemon de novo, a entrada sumiu. ✅

**A1 + A6 (2026-12-18).** O lead era um processo falso com token de sessão; os workers eram Codex 0.177.4 reais. A task tinha `max_minutes: 1`, e o passo 1 commitava `.step1` e depois rodava `sleep 90`.

1. O worker 1 commitou `.step1` e foi bloqueado por `round_timeout`. O worker foi encerrado.
2. `octryx task resume T-A1-FULL --reason "…" --json` → `IN_PROGRESS`, com `resumed` de origem `human` e `requests.task.resume` auditado. O lead recebeu a instrução do runtime citando `spawn_agent` com a task.
3. `agent.spawn` do lead na mesma task → `reassigned` `{from, to}`. O worker 2 subiu **no worktree do worker 1**, viu `.step1`, pulou o `sleep`, commitou `hello.txt`, os checks passaram e o revisor (Claude oneshot) aprovou: **`APPROVED`**.

A primeira tentativa, antes da A6, mostrou o buraco: depois do resume, a task ficava `IN_PROGRESS` sem worker, e `agent.spawn` exigia `CREATED`. Configs globais sem entradas de confiança dos diretórios de teste depois de todas as rodadas.

## Achados para os próximos passos

- **Worker Codex dentro do sandbox:**
  - não consegue rodar a suíte inteira: dois testes de identificação do chamador (D30) dependem da ancestralidade de processos, que o sandbox esconde;
  - não consegue commitar quando o worktree é linked (o `.git` comum fica fora das raízes graváveis);
  - não enxerga processos (`pgrep`/`ps`).
  
  Nesta execução, os commits e a suíte completa ficaram com o lead. Isso vale também para workers Codex dentro do Octryx, em worktree gerenciado: avaliar no item do sandbox de SO (raízes graváveis com o `.git` comum).
- **Status da tool MCP sem o id da run** (L1), já listado.

## Fechamento

Suíte no merge: ver o commit de merge na `main`. `check-sensitive` verde em todos os commits.

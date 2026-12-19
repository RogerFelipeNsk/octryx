# Relatório da Fase 2a — PTY e adapters em paralelo

Execução: `EXEC-003` (branches `exec/003-a` e `exec/003-b`).
Data: 2026-11-20.

As trilhas não foram mergeadas neste checkout. A Trilha A e a TASK-C1 estão descritas a partir do que o lead já aprovou no `status.yml`. A Trilha B está no branch `exec/003-b`. O X3 e o X5 ficam para o lead no merge.

---

## 1. Trilha A — `octryx-pty`

Crate de terminal. Não depende de `octryx-bus` nem de `octryx-adapters` (F2). Commits aprovados em `exec/003-a`: `2fe02c0` (A1), `aa3ad31` (A2), `b654d33` (A3).

| Peça | Papel |
| --- | --- |
| `PtySession` / `SpawnSpec` | Processo em PTY com `cwd` obrigatório, ambiente explícito (`env_clear` mais a lista), grupo de processos e `terminate`/`Drop` sem órfãos |
| `TerminalEmulator` | `vt100` com `ScreenSnapshot` implementando `ScreenView`, e `redraw_bytes()` para um cliente que chega depois |
| `OscExtractor` | OSC incremental (`BEL` ou `ST`), inclusive fragmentado. É por aqui que o `OSC 7501` do Codex chega ao adapter |
| `Csi6nDetector` | Responde `CSI 6 n` só quando não há cliente conectado |
| `attach` | Dois clientes recebem os mesmos bytes; um attach tardio recebe o redesenho; `focus` redimensiona o PTY |
| `SessionManager` | `SessionId` → sessão, `spawn`/`kill_all`/`Drop`. `SessionObserver` (`on_spawn`, `on_output`, `on_osc`, `on_exit`) é o gancho da EXEC-004, sem depender do bus |

O `portable-pty` ainda injeta `SHELL` depois do `env_clear`. O lead registrou isso como item low: na EXEC-004 o `SpawnSpec` deve passar `SHELL` de propósito.

## 2. Trilha B — `octryx-adapters`

Crate de plano de spawn e detecção de estado. Não abre PTY nem publica no bus. Commits em `exec/003-b`: `1297a5b` (B1, aprovada), `40fa218` (B2, rodada 2), `81f74a8` (B3), `eb3f4b8` (B4).

| Peça | Papel |
| --- | --- |
| `SessionSpec` / `SpawnPlan` | O que o Core já sabe e o plano puro (programa, args, env, arquivos, exclude) |
| `materialize` / `cleanup` | Grava só arquivos com o marcador da sessão (`"_octryx"` ou `# _octryx: <id>`) e um bloco no `info/exclude`. Recusa arquivo do usuário |
| `StateDetector` + `Deduping` | `on_output`, `on_osc`, `on_screen`, `on_hook`, `on_silence`, `on_exit`. A mesma `StateChange` seguida não é reemitida |
| `parse_hook` | Normaliza stdin de `octryx hook <harness> <evento>` e extrai `session_id`, `thread-id` ou `conversationId` |
| `replay` | Aplica um fixture JSONL no detector |

Adapters:

- `pty-generic`: prompt, permissão e silêncio. Saída bruta usa `StateSource::Screen` porque o enum compartilhado não tem variante de saída.
- `claude-code`: settings, MCP e plugin só em `session_dir`. Hooks com o binário entre aspas simples. `SessionStart` olha `source` (`compact` não derruba `Busy`). `Notification` com `notification_type: idle_prompt` não muda o estado; `permission_prompt` pede atenção.
- `codex`: overrides `-c` em argv TOML, com `env_vars` obrigatório no nome do token. Skill no worktree. `OSC 7501` é a fonte primária; `notify` só encerra o primeiro `thread-id`.
- `antigravity`: `.agents/` no worktree. Se `hooks.json` já é do usuário, não é sobrescrito e a tela também detecta `Busy`/`Idle`. O marcador fica dentro do grupo `octryx`, não na raiz do JSON.

O `SessionSpec` só tem o nome da variável do token. Os três adapters deixam `env[token_env]` vazio para o launcher preencher antes do spawn.

## 3. O que a EXEC-004 precisa ligar

1. `Adapter::prepare` → `materialize` → `SessionManager::spawn` com o `program`, os `args`, o `cwd` e o `env` do plano (token já preenchido, e `SHELL` explícito).
2. `SessionObserver::on_output` passa pelo extrator de OSC e pelo emulador, e chama `on_osc` / `on_screen`. `on_exit` chama o detector e, no fim, `cleanup`.
3. O comando `octryx hook` lê o stdin (no Codex, o JSON chega em argv e precisa ser entregue ao `parse_hook` como stdin) e chama `on_hook`.
4. Cada `StateChange` vira evento no bus (`agents.<id>.idle` e os demais). `NeedsAttention` continua sem injeção, como na §10.
5. `octryx init` (D23, TASK-C1) já cria os perfis `claude`, `codex`, `agy` e `cursor`. A EXEC-004 escolhe o adapter pelo perfil.

## 4. Critérios de saída

| ID | Evidência |
| --- | --- |
| X1 | Aprovada. `PtySession` subiu `claude` de verdade. O worker mediu 1,60 s; o lead reexecutou o teste `#[ignore]` em 1,02 s. |
| X2 | Fixtures sanitizados e replay: `fixtures/claude-code/session.jsonl` (e `notification-idle.jsonl`), `fixtures/codex/session.jsonl`, `fixtures/antigravity/session.jsonl`. Cada um passa por ocioso, ocupado, atenção e saída. No Antigravity o TUI deste worktree pedia para persistir a pasta confiável na config do CLI; isso não foi aceito. Os hooks são de um `agy -p` real 1.5.13; a tela de permissão é o snapshot da Fase 0 da mesma versão. |
| X3 | A confirmar pelo lead no merge. Este checkout não contém os commits da Trilha A, então os testes das duas trilhas ainda não rodaram juntos. |
| X4 | Aprovada na TASK-C1 (`003fa9b`): cancelamento a partir de `ASSIGNED`, `CHANGES_REQUESTED`, `BLOCKED` e `ESCALATED`; pedidos `requests.task.*` com `causation_id` na mesma transação; `octryx init` e o módulo `config`. |
| X5 | A confirmar pelo lead no merge. Nenhum arquivo de código é compartilhado entre as branches. O único arquivo editado dos dois lados é o `status.yml`, e ele não entra em commit. |

## 5. Divergências e propostas

1. **`Notification` do Claude Code.** O relatório da Fase 0 tratava todo `Notification` como `NeedsAttention`. Numa sessão real 2.1.329, 60 s depois do `Stop`, o payload veio com `notification_type: idle_prompt` e `message: "Claude is waiting for your input"`. Esse aviso não muda o estado. `permission_prompt` pede atenção. Tipo desconhecido não muda o estado e o payload vai para o log. Proposta: ajustar a tabela da §9.
2. **`SessionStart` com `source: compact`.** Pode ocorrer no meio de um turno. Só `startup`, `resume` e `clear` voltam a `Idle`.
3. **Comandos de hook.** Claude Code e Antigravity executam o comando via shell. O caminho do binário vai entre aspas simples, com apóstrofo escapado. O Codex usa argv e não precisa disso. O `command` do MCP também é argv.
4. **Marcador no `hooks.json` do `agy`.** Uma chave `"_octryx"` na raiz faz o CLI ignorar o arquivo, porque cada chave de topo é um hook. O marcador ficou dentro do grupo `octryx`. Conferido: com o campo aninhado, `SessionStart` disparou.
5. **`StateSource`.** Não há variante para bytes crus. O adapter genérico registra atividade de saída como `Screen`. Proposta: variante própria na EXEC-004, se o Core precisar distinguir.
6. **Token.** O spec carrega o nome da variável, não o valor. O plano deixa o valor vazio de propósito.
7. **Codex `notify`.** O CLI entrega o JSON como argumento, não como stdin. O filtro pelo primeiro `thread-id` segurou o notify de título, que nesta gravação chegou cerca de 1 s depois do thread principal (`last-assistant-message: "42"` e, em seguida, o título).
8. **Cancelar permissão.** No Claude Code, Esc não dispara `Stop`; a volta a `Idle` é a tela. No Codex, Esc emite `working` e só então `idle`, então o replay tem um `Busy` extra. `state=clear` não muda o estado e vem antes do exit.
9. **`agy` e a pasta confiável.** O diálogo do TUI grava o caminho em `trustedWorkspaces` do settings do CLI. Worktree novo não herda a confiança do diretório pai. A EXEC-004 precisa de uma forma de subir o TUI sem editar essa lista, ou de o operador confiar o worktree antes.

## 6. Aprendizados do protocolo paralelo

- O `status.yml` único aguentou edição concorrente quando cada worker relia o arquivo e substituía só o bloco da própria tarefa, ancorando o evento antes de `handoff:`. Durante a B2 o outro worker concluiu A1–A3 e C1 e o lead aprovou a Trilha A, sem perda de evento.
- A TASK-C1 saiu do pool no meio da B1. Quem espera uma tarefa de pool precisa reler o `claimed_by` na hora, não no começo da sessão.
- A reivindicação com espera de 5 s e nova leitura segurou a C2. No Core isso tem que ser um CAS de verdade: gravar `claimed_by` e conferir de novo não é transação.
- Tarefa com fixture de harness real domina o tempo (gravação, sanitização, `check-sensitive`). O relógio sugerido da tarefa não cobre essa espera.
- Evidência em string YAML entre aspas duplas quebra se o texto tiver aspas. Bloco literal `|` é mais seguro para nota longa.
- A cópia do `status.yml` dentro do worktree fica velha. Só o caminho absoluto do plano vale.

## 7. Pool

TASK-C1 aprovada pelo lead às 11:27. Esta TASK-C2 é o relatório. Não houve disputa de reivindicação além da espera de 5 s da C2.

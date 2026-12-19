# Codex CLI — Capacidades

- Versão testada: `codex-cli 0.169.0`
- Data: 2026-11-20
- Ambiente: macOS, PTY via `pty-probe` (`portable-pty` 0.9 + `vt100` 0.18, `TERM=xterm-256color`)

## Resumo

O Codex CLI combina um modo `exec` sólido (`--json`, `--output-schema`, `exec resume`), override granular via `-c key=value` (TOML), um protocolo RPC completo em evolução (`codex app-server`), enfileiramento nativo via `codex queue` e uma descoberta crítica no PTY: emissão nativa completa de sequências **`OSC 7501`** cobrindo todo o ciclo de estados (`state=idle`, `state=working`, **`state=blocked:app=codex:kind=permission`**, `state=done` e `state=clear`). Em contrapartida, impõe três pontos críticos para o adapter: (1) **variáveis de ambiente não são herdadas automaticamente pelos servidores MCP**, exigindo `mcp_servers.<id>.env_vars=["OCTRYX_SESSION_TOKEN"]` via `-c`; (2) `hooks.json` exige revisão/confiança interativa (`Hooks need review`) quando alterado, ao passo que `notify` via `-c` funciona sem prompt, mas dispara também para sub-threads internos (ex.: gerador de título); e (3) **`Ctrl-o` conflita** no TUI (copia a última mensagem para o clipboard).

## Garantias de não alteração de configuração global

- Nenhuma alteração foi feita em `~/.codex/` (verificado por timestamps antes e após os probes: `~/.codex/config.toml` em `Nov 18 13:05` e `~/.codex/hooks.json` em `Oct 18 19:41`).
- Overrides por sessão usaram `-c key=value`; para o probe interativo em PTY sem gravar `trust_level` no `~/.codex/config.toml` do usuário, foi usado um `CODEX_HOME` temporário em `/tmp` com symlink para `~/.codex/auth.json`, removido ao final.

## Capacidades

### C01 — Modo não interativo
- **Status:** confirmado
- **Evidência:** `codex exec --json -s read-only "responda apenas OK"` retornou exit code `0`, JSONL estruturado e `thread_id`. Também possui subcomando dedicado `codex review` (`--uncommitted`, `--base`, `--commit`) e `--ephemeral` / `--ignore-user-config`.
- **Implicação para o Octryx:** Excelente para `Reviewer` em modo `oneshot` usando `codex exec --json -s read-only --output-schema <arquivo>` (garante JSON aderente ao schema de veredito do Octryx).

### C02 — Saída estruturada
- **Status:** confirmado
- **Evidência:** `codex exec --json` emite NDJSON com eventos `thread.started` (`thread_id`), `turn.started`, `item.started` / `item.completed` (`agent_message`, `command_execution`, `mcp_tool_call`) e `turn.completed` (`usage`). Com `--output-schema`, a saída final de `agent_message.text` sai em JSON estrito (`"{\"ok\":true}"`).
- **Implicação para o Octryx:** `turn.completed` identifica o fim de turno no modo `oneshot`; `thread.started.thread_id` fornece o id nativo da sessão imediatamente no início da execução.

### C03 — Entrada estruturada contínua
- **Status:** confirmado (via `codex app-server`, experimental)
- **Evidência:** Gerados os JSON Schemas oficiais com `codex app-server generate-json-schema --out spikes/harness-probes/codex/out/app-server-schema`. O protocolo usa JSON-RPC 2.0 sobre `stdio://`, `unix://` ou `ws://`, expondo:
  - **109 `ClientRequest`:** `initialize`, `thread/start`, `thread/resume`, `thread/fork`, `turn/start`, `turn/steer` (injeção mid-turn), `turn/interrupt`, `review/start`, `command/exec`, `hooks/list`, `skills/extraRoots/set`, `config/mcpServer/reload`.
  - **10 `ServerRequest` (pedidos ao cliente):** `item/commandExecution/requestApproval`, `item/fileChange/requestApproval`, `item/permissions/requestApproval`, `item/tool/requestUserInput`, `mcpServer/elicitation/request`.
  - **86 `ServerNotification`:** `thread/started`, `turn/started`, `turn/completed`, `item/agentMessage/delta`, `hook/started`, `hook/completed`, `thread/queue/changed`, `thread/status/changed`.
- **Implicação para o Octryx:** Na v1 o worker interativo usa PTY visível (inclusive `codex resume --remote` já permite acoplar a TUI a um `app-server`!), tornando `codex app-server` um candidato forte para Fase 6 (adapter estruturado unificado sem scraping de tela).

### C04 — MCP por sessão
- **Status:** confirmado (com ressalva de `approval_mode` em modo não interativo)
- **Evidência:** Configurado via `-c`:
  `-c 'mcp_servers.octryx-probe.command="python3"' -c 'mcp_servers.octryx-probe.args=[...]' -c 'mcp_servers.octryx-probe.tools.octryx_probe_ping.approval_mode="approve"'`.
  Sem `approval_mode="approve"`, o `codex exec` rejeitou a tool (`"MCP tool call requires approval, but approval policy is never"`); com `approval_mode="approve"`, conectou ao `test_mcp_server.py` e executou `octryx_probe_ping` com sucesso.
- **Implicação para o Octryx:** Injeção 100% por linha de comando via `-c`, sem editar `~/.codex/config.toml`. Para tools do Octryx (`read_inbox`, `ack`, `wait_for_events`, `send`, `ask`, `reply`), injetar `approval_mode="approve"` por tool na config da sessão evita bloqueios desnecessários em `exec` e fluxos automatizados.

### C05 — Settings e hooks por sessão
- **Status:** parcial
- **Evidência:**
  - Settings via `-c key=value` funcionam por sessão para quase tudo (`notify`, `mcp_servers.*`, `model`, `sandbox_mode`, `check_for_update_on_startup=false`).
  - Exceção importante no PTY interativo: `-c 'projects."<cwd>".trust_level="trusted"'` **não** suprimiu a tela `Folder access: Trust this folder?` (só foi suprimido via `CODEX_HOME` temporário com `config.toml` local).
  - Hooks estilo `hooks.json` (`hooks = true` em `codex features list`) **disparam um modal interativo `Hooks need review`** quando há hooks novos/alterados (`evidence` / `out/pty/03_after_multiline_paste.txt`), exigindo persistência em `.hook-trust` ou a flag `--dangerously-bypass-hook-trust` (evitada pelas regras de segurança).
- **Implicação para o Octryx:** Usar `-c notify=[...]` para notificações sem prompt de confiança; se quiser usar `hooks.json` sem tocar `~/.codex/`, avaliar `CODEX_HOME` por sessão ou aguardar evolução do `app-server`.

### C06 — Eventos de hook
- **Status:** parcial
- **Evidência:**
  - `notify` configurado via `-c 'notify=[...]'` testado com sucesso tanto em `codex exec` quanto no PTY interativo (`out/notify.jsonl` e `out/notify_pty.jsonl`). Recebe o payload JSON como **argumento CLI** (`argv[1]`, não stdin) com `type: "agent-turn-complete"`, `thread-id`, `turn-id`, `cwd`, `client` (`"codex-tui"` ou `"codex_exec"`), `input-messages` e `last-assistant-message`.
  - **Descoberta importante:** no TUI interativo, a geração automática de título da conversa também dispara `notify` (`client: "codex-tui"`, `input-messages: ["Generate a concise, single-line task title..."]`), porém com um **`thread-id` diferente** do thread principal!
  - `hooks.json` (inspecionado via schema `HookEventName` em `codex_app_server_protocol.v2.schemas.json`) define os eventos `sessionStart`, `sessionEnd`, `userPromptSubmit`, `preToolUse`, `postToolUse`, `permissionRequest`, `stop`, `interrupt`, entre outros — mas exige trust interativo por sessão (ver C05).
- **Implicação para o Octryx:** `notify` dá `Idle` (fim de turno) confiável se o adapter filtrar pelo `thread-id` da sessão principal (descartando o sub-thread de título). Para cobrir **`Busy`**, **`Idle`** e **`NeedsAttention`** sem `hooks.json`, a fonte primária é **OSC 7501** no fluxo do PTY (`state=working:app=codex`, `state=blocked:app=codex:kind=permission`, `state=idle:app=codex`, `state=done:app=codex` e `state=clear` ao encerrar — detalhado em C12), ficando o scraping de tela como fallback.

### C07 — Comandos customizados
- **Status:** parcial
- **Evidência:** `codex` descobre skills em `<repo>/.agents/skills/` ou `$CODEX_HOME/skills/` (e no `app-server` via RPC `skills/extraRoots/set`), não havendo flag direta de CLI equivalente a `--plugin-dir` do Claude Code. Um `CODEX_HOME` isolado por sessão (symlinkando `auth.json` e apontando `skills/`) permite injetar slash commands/skills sem tocar `~/.codex/` nem o working tree do projeto.
- **Implicação para o Octryx:** Injeção por sessão de comandos como `/dispatch` e `/ask` no Codex depende de `CODEX_HOME` por sessão (com symlink de `auth.json`) ou criação de `.agents/skills/` temporário ignorado pelo git no worktree.

### C08 — Id de sessão nativo
- **Status:** confirmado
- **Evidência:** Em `codex exec --json`, o primeiro evento é `{"type":"thread.started","thread_id":"01a1f72e-e3c6-7801-91b8-cc5885534226"}`. No modo interativo com `notify`, o campo `"thread-id"` vem no JSON de `argv[1]`, e as chamadas MCP recebem `_meta["x-codex-turn-metadata"]["thread_id"]` e `session_id` (observado em `out/mcp_env.jsonl`).
- **Implicação para o Octryx:** Assim que o agente faz a primeira chamada MCP ao Octryx (ex.: `read_inbox`) ou completa o primeiro turno via `notify`, o Core captura o `thread_id` real sem precisar raspar arquivo em `~/.codex/sessions/`.

### C09 — Retomada
- **Status:** confirmado
- **Evidência:** `codex exec resume --json 01a1f72e-e3c6-7801-91b8-cc5885534226 "responda apenas RESUME_OK"` retomou a sessão preservando o mesmo `thread_id` e respondendo `RESUME_OK`. No modo interativo existe `codex resume [SESSION_ID]` e `--last` (além de `--include-non-interactive`).
- **Implicação para o Octryx:** Retomada nativa da Fase 4 funciona diretamente via `codex resume <thread_id>`.

### C10 — Timeout de tool MCP
- **Status:** parcial
- **Evidência:** Documentação e configuração validada via `-c 'mcp_servers.octryx-probe.tool_timeout_sec=120'` (aceito sem erro em `codex exec`). O padrão documentado do Codex é **60 segundos** por chamada MCP (`tool_timeout_sec = 60`), configurável por servidor via `-c`. Não foi executado teste de espera de 60s para observar o corte em tempo real.
- **Implicação para o Octryx:** Crítico para `wait_for_events`: manter o timeout padrão de `wait_for_events` abaixo de 60s (ex.: 45s) ou configurar `tool_timeout_sec = 300` por sessão via `-c` ao subir `octryx mcp`.

### C11 — Mensagens durante o turno
- **Status:** confirmado
- **Evidência:** Testado `codex queue --thread 01a1f72e-e3c6-7801-91b8-cc5885534226 --message "responda apenas QUEUE_CMD_OK"` → retornou exit code `0` com `Queued message 01a1f72f-e6ea-78b2-8622-d982ff51ca58 for thread 01a1f72f-e3c6-7801-91b8-cc5885534226.`. Além disso, `app-server` possui `turn/steer` e notificação `thread/queue/changed`.
- **Implicação para o Octryx:** Em estado `Busy` (sabendo o `thread_id`), o adapter do Codex tem uma alternativa limpa à injeção no PTY: `codex queue --thread <id> --message "[octryx] ..."` (ou `codex queue --resume`).

### C12 — Comportamento no PTY
- **Status:** confirmado (com observação sobre queries VT após resize e emissão completa de `OSC 7501`)
- **Evidência:** Testado via `pty-probe` (`probe-pty.probe`, snapshots em `evidence/`, transições em `evidence/osc7501_timeline.txt`):
  - `120x40` (`01_idle_120x40.txt`) e `80x24` (`02_resized_80x24.txt`) renderizam bem com logo/cursor/status bar.
  - **Alternate screen:** `raw.log` usa `\x1b[?1049h` por padrão (e CLI oferece `--no-alt-screen`).
  - **Queries VT no startup e resize:** o Codex envia `CSI ? u` (Kitty keyboard), `CSI c`, `CSI 6 n` (`\x1b[6n`) e `OSC 10/11` no startup, e `\x1b[6n` após `SIGWINCH` (`resize`). Quando o emulador headless não responde a `\x1b[6n`, o Codex aguarda ~2,0s de timeout antes de redesenhar.
  - **Estados `OSC 7501` observados (`11` emissões no `raw.log` de `probe-pty.probe`):**

    | Sequência (`\x1b]7501;...\x1b\\`) | Ocorrências | Contexto em que é emitida | Estado Octryx |
    | --- | --- | --- | --- |
    | `state=idle:app=codex` | 4x | Prompt inicial pronto; retorno ao prompt após checagem de boot, após cancelar permissão com `Esc` e ao focar/interagir depois de um turno. | `Idle` |
    | `state=working:app=codex` | 4x | Submissão de prompt (`Enter`), tarefa interna no boot e transição imediata após cancelar permissão antes de voltar a `idle`. | `Busy` |
    | `state=blocked:app=codex:kind=permission` | 1x | Emitida 2 ms antes de o diálogo `Would you like to run the following command?` estabilizar na tela (`04_permission_dialog.txt`). | `NeedsAttention` |
    | `state=done:app=codex` | 1x | Conclusão de turno com resposta gerada (`42`), antes da próxima interação. | `Idle` |
    | `state=clear` | 1x | Emitida no encerramento da TUI (`Ctrl-c`, junto com `\x1b[0 q\x1b[?25h`) para limpar o indicador de estado no terminal hospedeiro. | reset / pré-`Exited` |

  - Transições observadas em `evidence/osc7501_timeline.txt`:
    - Pedido de permissão cancelado: `working` → `blocked:app=codex:kind=permission` → (`Esc`) → `working` → `idle`.
    - Encerramento da sessão: `idle` → (`Ctrl-c`) → `state=clear` → `exit`.
- **Implicação para o Octryx:** Em `octryx-pty` (quando rodando em background sem cliente conectado no `attach`), responder a `CSI 6 n` com a posição do cursor do `vt100` evita atrasos de 2s em resizes; e interceptar **`OSC 7501`** no parser de saída fornece detecção estruturada em tempo real dos três estados (`Busy`, `Idle` e `NeedsAttention`), sem depender de scraping de tela como caminho principal.

### C13 — Injeção de texto
- **Status:** confirmado
- **Evidência:** Em `probe-pty.probe`:
  - `send` + `key Enter` (`\r`) submete o prompt normalmente.
  - `paste "linha1\nlinha2"` (*bracketed paste*) inseriu as duas linhas no prompt (`evidence/03_after_multiline_paste.txt`: `› linha1\n  linha2`) sem submeter prematuramente.
  - Nota prática: se um texto for enviado durante a janela de espera de `\x1b[6n` após resize sem resposta, pode ser descartado/atrasado.
- **Implicação para o Octryx:** Usar *bracketed paste* + `\r` quando em `Idle` (e evitar enviar imediatamente após resize sem aguardar settle ou responder `CSI 6 n`).

### C14 — Detecção visual de estado
- **Status:** confirmado
- **Evidência:** Snapshots em `spikes/harness-probes/codex/evidence/` e sequência `timeline.jsonl` (`evidence/osc7501_timeline.txt`):
  - **Idle (`01_idle_120x40.txt`, `06_after_turn.txt`):** linha `› Ask Codex to do anything` e rodapé `← for agents · ? for shortcuts`; precedido por `OSC 7501 state=idle:app=codex` ou `state=done:app=codex`.
  - **Busy (`timeline.jsonl`):** linha `• Working (0s • esc to interrupt)` + spinner no título OSC 0 + `OSC 7501 state=working:app=codex`.
  - **NeedsAttention (`04_permission_dialog.txt` + `osc7501_timeline.txt` linha 421):** bloco `Would you like to run the following command?`, `Reason: ...`, opções `› 1. Yes, proceed (y)`, `2. Yes, and don't ask again...`, `3. No, and tell Codex what to do differently (esc)` e rodapé `Press enter to confirm or esc to cancel`, acompanhado da emissão de **`OSC 7501 state=blocked:app=codex:kind=permission`**.
- **Implicação para o Octryx:** Usar **`OSC 7501`** como fonte primária de `Busy` (`state=working`), `Idle` (`state=idle`/`state=done`) e `NeedsAttention` (`state=blocked:app=codex:kind=permission`), complementado por `notify` (com filtro por `thread-id`). A regex de tela (`Would you like to run|Press enter to confirm or esc to cancel`) fica apenas como **fallback** secundário no `vt100`.

### C15 — Conflito de teclas
- **Status:** confirmado (conflito em `Ctrl-o`; alternativas livres)
- **Evidência:** Em `probe-pty.probe`:
  - `key C-o` (`0x0f`) **disparou ação no Codex** (`evidence/07_after_ctrl_o.txt`: `• Copying last message…` / `• Copied last message to clipboard`).
  - `key C-]` (`0x1d`, `evidence/08_after_ctrl_rbracket.txt`) e `key "C-\\"` (`0x1c`, `evidence/09_after_ctrl_backslash.txt`) não tiveram nenhum efeito no Codex.
- **Implicação para o Octryx:** `Ctrl-o` conflita com **tanto Claude Code quanto Codex**. `Ctrl-]` segue livre nos dois harnesses.

### C16 — Permissões e sandbox
- **Status:** confirmado
- **Evidência:** `--help` oferece `-s, --sandbox` (`read-only`, `workspace-write`, `danger-full-access`) e `-a, --ask-for-approval` (`on-request`, `never`). Validado em `codex exec -s read-only --output-schema ...` (funcionando) e no PTY com `-s read-only -a on-request` (bloqueou e pediu aprovação para `mkdir ./octryx_codex_perm_never_run` em `04_permission_dialog.txt`).
- **Implicação para o Octryx:** Para `Reviewer` só leitura, `codex exec -s read-only --ephemeral --output-schema <verdict.schema.json>` garante sandbox de leitura e JSON estruturado.

### C17 — Herança de ambiente
- **Status:** parcial (requer `env_vars` explícito no MCP)
- **Evidência:** Testado com `OCTRYX_PROBE_TOKEN="probe-token-codex-123"`:
  - **Sem `env_vars` (`out/mcp.jsonl`):** Codex filtrou o ambiente do processo MCP para apenas 9 variáveis (`PATH`, `TERM` etc.), **removendo `OCTRYX_PROBE_TOKEN`**.
  - **Com `-c 'mcp_servers.octryx-probe.env_vars=["OCTRYX_PROBE_TOKEN"]'` (`out/mcp_env.jsonl`):** o servidor MCP recebeu `"OCTRYX_PROBE_TOKEN": "probe-token-codex-123"` (`token_present: true`).
  - O script `notify` herdou `OCTRYX_PROBE_TOKEN` diretamente (`out/notify.jsonl`).
- **Implicação para o Octryx:** **Obrigatório** no adapter Codex: sempre passar `-c 'mcp_servers.octryx.env_vars=["OCTRYX_SESSION_TOKEN"]'` (ou `shell_environment_policy` / `mcp_servers.octryx.env`), senão o shim `octryx mcp` não recebe o token de autenticação!

### C18 — Autenticação
- **Status:** confirmado
- **Evidência:** Tanto `codex exec` quanto `codex` interativo (inclusive com `CODEX_HOME` temporário apontando por symlink para `~/.codex/auth.json`) autenticaram normalmente sem prompt extra nem chave adicional.
- **Implicação para o Octryx:** Funciona com o login prévio do usuário (`~/.codex/auth.json`). Se o Octryx optar por isolar `CODEX_HOME` por sessão com symlink de `auth.json`, será necessária validação prévia de segurança (permissões estritas, limpeza garantida e controle de exposição da credencial).

## Estratégia de adapter recomendada

- **Spawn (`interactive`, lead/worker):**
  - **Caminho preferido:** passar overrides por linha de comando com `-c` (sem isolar/expor `auth.json`):
    - `-c 'mcp_servers.octryx.command="octryx"'` `-c 'mcp_servers.octryx.args=["mcp"]'`
    - `-c 'mcp_servers.octryx.env_vars=["OCTRYX_SESSION_TOKEN"]'`
    - `-c 'mcp_servers.octryx.tool_timeout_sec=300'`
    - `-c 'mcp_servers.octryx.tools.<tool>.approval_mode="approve"'` para tools do Octryx
    - `-c 'notify=["octryx","signal","codex-notify"]'`
  - **Opção secundária (a validar em segurança):** `CODEX_HOME` temporário por sessão com symlink para `~/.codex/auth.json` e `config.toml` mínimo (necessário apenas se precisar injetar `skills/` fora do worktree ou suprimir `Trust this folder?`). Antes de adotar na Fase 2, validar permissões estritas (`0700`), limpeza garantida em saída/panic e risco de exposição da credencial em diretório controlado pelo Octryx.
  - Exportar `OCTRYX_SESSION_TOKEN` no ambiente da sessão.
- **Spawn (`oneshot`, reviewer):**
  - `codex exec --json --ephemeral -s read-only --output-schema <verdict_schema.json> "<prompt>"` (e `codex review` quando aplicável).
- **Detecção de estado:**
  - **Fonte primária (`Busy` / `Idle` / `NeedsAttention`):** parser **`OSC 7501`** no fluxo do PTY:
    - `state=working:app=codex` → `Busy`
    - `state=blocked:app=codex:kind=permission` → `NeedsAttention`
    - `state=idle:app=codex` / `state=done:app=codex` → `Idle`
    - `state=clear` → reset do estado visual no encerramento da TUI (junto com exit do processo → `Exited`).
  - **Fontes secundárias / fallback:** `notify` (filtrando pelo `thread-id` principal para descartar sub-threads de título) como confirmação de fim de turno; regex na tela `vt100` (`Would you like to run the following command?` / `Press enter to confirm or esc to cancel`) apenas como fallback de `NeedsAttention`.
- **Entrega de eventos:**
  - `Idle`: *bracketed paste* + `\r` (evitando enviar logo após `SIGWINCH` sem responder `CSI 6 n`).
  - `Busy`: `codex queue --thread <thread_id> --message "[octryx] ..."` (ou carona MCP).
  - `NeedsAttention`: não injetar; escalar.
- **Retomada:**
  - `codex resume <thread_id>` (capturado via `_meta.x-codex-turn-metadata.thread_id` na primeira chamada MCP ou via `notify`).

## Fontes

- Inspeção local: `codex --help`, `codex exec --help`, `codex resume --help`, `codex queue --help`, `codex app-server --help`, `codex features list`
- Schemas gerados localmente: `codex app-server generate-json-schema` (`ClientRequest.json`, `ServerRequest.json`, `ServerNotification.json`, `codex_app_server_protocol.v2.schemas.json`)
- Probes locais reproduzíveis: `spikes/harness-probes/codex/`
- Documentação Codex (`tool_timeout_sec`, `hooks`): https://developers.openai.com/codex/

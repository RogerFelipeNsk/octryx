# Claude Code — Capacidades

- Versão testada: `2.1.329 (Claude Code)`
- Data: 2026-11-20
- Ambiente: macOS, PTY via `pty-probe` (`portable-pty` 0.9 + `vt100` 0.18, `TERM=xterm-256color`)

## Resumo

O Claude Code oferece a integração programática mais completa esperada para o Octryx: suporta configuração integral **por sessão** sem tocar `~/.claude/` via `--settings`, `--mcp-config --strict-mcp-config`, `--plugin-dir` e `--session-id`/`--resume`. Hooks (`SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Stop`, `SessionEnd`) disparam em ordem determinística com `session_id` no JSON de entrada e herdam variáveis de ambiente (`OCTRYX_*`). Também possui streaming bidirecional em `stream-json`, enfileiramento nativo no PTY durante o turno e modos restritos (`plan`, `--restricted`, `--tools`) adequados ao revisor. O principal ponto de atenção é o **conflito de `Ctrl-o`**: no TUI do Claude Code, `Ctrl-o` alterna a visualização do transcript detalhado (`verbose`), exigindo escolha de outro prefixo padrão (ex.: `Ctrl-]`) ou rebind.

## Garantias de não alteração de configuração global

- Nenhuma alteração foi feita em `~/.claude/` (verificado por timestamp de `~/.claude/settings.json` antes e após os probes: `Nov 4 00:24`).
- Todos os probes usaram flags estritamente por sessão: `--settings <arquivo>`, `--mcp-config <arquivo> --strict-mcp-config` e `--plugin-dir <dir>`.

## Capacidades

### C01 — Modo não interativo
- **Status:** confirmado
- **Evidência:** `claude -p --output-format json --tools "" -- "responda apenas OK"` retornou exit code `0` com JSON único (`"subtype":"success","is_error":false,"result":"OK","stop_reason":"end_turn","session_id":"cb978c6b-0a57-40a6-9e5c-972be9dc1de3"`). Atenção: `--tools` é variádica, portanto o prompt deve vir antes dela ou após `--`.
- **Implicação para o Octryx:** Ideal para o papel de `Reviewer` em modo `oneshot` e tarefas auxiliares determinísticas. Sempre passar `--` antes do prompt posicional para evitar ambiguidade com opções variádicas (`--tools`, `--allowedTools`, `--mcp-config`).

### C02 — Saída estruturada
- **Status:** confirmado
- **Evidência:** Testado `--output-format json` e `--output-format stream-json --verbose --include-hook-events`. No modo `stream-json`, cada linha é um JSON tipado: `system` (`subtype: "init"`, `"hook_started"`, `"hook_response"`), `assistant` (mensagens e `tool_use`), `user` (`tool_result`), `rate_limit_event`, e evento terminal `{"type":"result","subtype":"success","stop_reason":"end_turn","terminal_reason":"completed","is_error":false,"result":"OK","session_id":"..."}`.
- **Implicação para o Octryx:** O evento `type == "result"` identifica com precisão o fim de execução no modo `oneshot`, enquanto `assistant`/`tool_use` e `hook_response` permitem telemetria rica sem scraping de tela.

### C03 — Entrada estruturada contínua
- **Status:** confirmado
- **Evidência:** `printf '{"type":"user","message":{"role":"user","content":"responda apenas S1"}}\n{"type":"user","message":{"role":"user","content":"responda apenas S2"}}\n' | claude -p --input-format stream-json --output-format stream-json --verbose --tools ""` manteve a mesma sessão (`session_id: "499ef9ab-c920-4752-9ba4-413039d36a7c"`) viva entre dois turnos sequenciais, emitindo `result_index: 0` (`"result":"S1"`) e `result_index: 1` (`"result":"S2"`).
- **Implicação para o Octryx:** Na v1 o worker interativo usa PTY visível (`interactive`), mas o suporte nativo a NDJSON bidirecional (`stream-json`) viabiliza um adapter headless futuro ou canal de controle estruturado sem PTY.

### C04 — MCP por sessão
- **Status:** confirmado
- **Evidência:** `--mcp-config spikes/harness-probes/claude-code/mcp-config.json --strict-mcp-config --allowedTools "mcp__octryx-probe__octryx_probe_ping"` conectou apenas ao servidor `octryx-probe` (`"mcp_servers":[{"name":"octryx-probe","status":"connected","source":"dynamic"}]`), ignorando servidores globais/de projeto, executou `server/discover` -> `initialize` -> `notifications/initialized` -> `tools/list` -> `tools/call` no `test_mcp_server.py`.
- **Implicação para o Octryx:** Injeção de `octryx mcp` por sessão é direta e isolada com `--mcp-config <json> --strict-mcp-config` (ou incluindo servidores do projeto mesclados quando desejado).

### C05 — Settings e hooks por sessão
- **Status:** confirmado
- **Evidência:** `--settings spikes/harness-probes/claude-code/settings-hooks.json` injetou hooks `command` tanto em `-p` quanto no modo interativo no PTY sem modificar `~/.claude/settings.json`. Também existem `--setting-sources user,project,local` e `--bare` para controlar o que é herdado.
- **Implicação para o Octryx:** O launcher pode gerar um arquivo temporário `.octryx/claude-settings-<session>.json` (ou JSON inline) e passá-lo em `--settings`, mantendo a configuração global do usuário intocada.

### C06 — Eventos de hook
- **Status:** confirmado
- **Evidência:** Testado com `spikes/harness-probes/common/hook_recorder.py`:
  1. **Ciclo prompt → resposta → fim de turno (`-p` com chamada MCP):** dispararam em ordem `SessionStart` (`source: "startup"`), `UserPromptSubmit`, `PreToolUse` (`ToolSearch`, depois `mcp__octryx-probe__octryx_probe_ping`), `PostToolUse`, `Stop` (`stop_hook_active: false`, `last_assistant_message: "OK"`) e `SessionEnd` (`reason: "other"`).
  2. **Pedido de permissão (PTY interativo com `--permission-mode manual --tools Bash`):** prompt `"execute bash: mkdir /tmp/octryx_perm_probe_dir"` disparou `SessionStart` → `UserPromptSubmit` → `PreToolUse` (`tool_name: "Bash"`) → `PermissionRequest` (com `tool_name`, `tool_input` e `permission_suggestions`) → ao cancelar com `Esc` e `/exit`, disparou `SessionEnd` (`reason: "prompt_input_exit"`). `Notification` não disparou nesse fluxo curto de permissão imediata.
  Todos os payloads trouxeram `session_id`, `transcript_path` e `cwd`.
- **Implicação para o Octryx:** Mapeamento direto e altamente confiável para a máquina de estados da sessão:
  - `UserPromptSubmit` → `Busy`
  - `PermissionRequest` (e `Notification` para outros avisos) → `NeedsAttention`
  - `Stop` → `Idle`
  - `SessionEnd` → `Exited` (complementado pelo exit do processo)

### C07 — Comandos customizados
- **Status:** confirmado
- **Evidência:** Criado plugin mínimo temporário em `spikes/harness-probes/claude-code/test-plugin/` (`.claude-plugin/plugin.json` + `commands/octryx-ping.md`) e executado `claude -p --plugin-dir spikes/harness-probes/claude-code/test-plugin --output-format json --tools "" -- "/octryx-probe-plugin:octryx-ping"`, que retornou `"result":"PLUGIN_OK"`.
- **Implicação para o Octryx:** Slash commands (`/dispatch`, `/ask`, `/status`, `/pause`, `/end`) podem ser injetados **por sessão** sem escrever em `~/.claude/` ou `.claude/`, usando `--plugin-dir`. Ponto de atenção: comandos de plugin ficam sob namespace `<plugin>:<comando>` (ex.: `/octryx:dispatch`).

### C08 — Id de sessão nativo
- **Status:** confirmado
- **Evidência:** O UUID da sessão (`session_id`, ex.: `d9f53ca3-d1dc-4bb4-900f-bbc249385c4b`) aparece no payload JSON de **todos** os hooks (`SessionStart`, `UserPromptSubmit`, `Stop` etc.), no evento `system/init` do `stream-json` e no JSON final do `-p --output-format json`. Além disso, a flag `--session-id <uuid>` permite que o próprio Core escolha o UUID determinístico no spawn.
- **Implicação para o Octryx:** O Core pode gerar um UUID e passá-lo via `--session-id <uuid>` no spawn (sabendo o id antes mesmo do primeiro evento) e ainda confirmar via hook `SessionStart`.

### C09 — Retomada
- **Status:** confirmado
- **Evidência:** `claude -p --resume cb978c6b-0a57-40a6-9e5c-972be9dc1de3 --output-format json --tools "" -- "responda apenas OK2"` retomou a sessão criada no teste C01 preservando o `session_id` e respondendo `"result":"OK2"`. Também oferece `-c, --continue` (mais recente do diretório) e `--fork-session`. Em modo interativo, `--resume <id>` reabre a conversa diretamente.
- **Implicação para o Octryx:** Retomada nativa da Fase 4 (`claude --resume <id>` para lead e workers) funciona tanto interativa quanto não interativamente.

### C10 — Timeout de tool MCP
- **Status:** parcial
- **Evidência:** Documentação oficial e `--help` indicam que `MCP_TOOL_TIMEOUT` (em ms, configurável via ambiente por sessão ou campo `"timeout"` no config do servidor MCP) controla o timeout de chamadas MCP, com padrão documentado muito alto (`100_000_000` ms ≈ 28h) e `MCP_TIMEOUT` para inicialização do servidor. Não foi realizado teste de espera longa de minutos localmente para medir o corte real.
- **Implicação para o Octryx:** Como o padrão do Claude Code é alto, o gargalo de `wait_for_events` tende a vir dos outros harnesses; ainda assim, o Octryx deve fixar `MCP_TOOL_TIMEOUT` explicitamente no ambiente da sessão (ou usar timeout de `wait_for_events` de ~30–60s com rechamada em loop).

### C11 — Mensagens durante o turno
- **Status:** confirmado
- **Evidência:** Teste em PTY (`spikes/harness-probes/claude-code/probe-queue.probe`, snapshot `evidence/09_after_midturn_queue.txt`): enviado prompt `"escreva 6 frases curtas numeradas sobre rust"` + `Enter`; após `1200ms` (durante a geração), enviado `"responda apenas QUEUE_TEST_OK"` + `Enter`. O Claude Code concluiu a primeira resposta e executou imediatamente o segundo prompt em seguida, exibindo `QUEUE_TEST_OK`. O `init` do `stream-json` também expõe capabilities de fila (`interrupt_receipt_v1`, `interrupt_cancel_queued_v1`, `interrupt_requeue_taken_v1`).
- **Implicação para o Octryx:** Apesar de o input digitado durante `Busy` ser enfileirado no TUI, a entrega recomendada na v1 continua sendo via hooks/MCP em `Busy` (ou aguardar `Idle` antes de injetar no PTY) para evitar colisão visual com digitação humana.

### C12 — Comportamento no PTY
- **Status:** confirmado
- **Evidência:** Testado via `pty-probe` (`probe-pty.probe`):
  - `120x40` (`evidence/01_idle_120x40.txt`) e `80x24` (`evidence/02_resized_80x24.txt`) renderizam com bordas, prompt `❯` e barra de status alinhados.
  - `resize 80 24` e volta para `120 40` reajustam a TUI corretamente sem artefatos.
  - `raw.log` contém sequências `\x1b[?1049h` e `\x1b[?1049l` (usa **alternate screen** na TUI / modais).
- **Implicação para o Octryx:** Como usa alternate screen e redesenho complexo via Ink/React, o `mini-mux` e o `octryx-pty` devem sempre manter o estado no `vt100` (incluindo alternate grid) e redesenhar via `state_formatted()` ao trocar de sessão.

### C13 — Injeção de texto
- **Status:** confirmado
- **Evidência:** Em `probe-pty.probe` e `probe-queue.probe`:
  - `send` seguido de `key Enter` (`\r`) submete o prompt normalmente.
  - `paste "linha1\nlinha2"` (*bracketed paste* `ESC[200~...ESC[201~`) inseriu as duas linhas na caixa de entrada (`evidence/03_after_multiline_paste.txt`: `❯ linha1\n  linha2`) **sem submeter antes da hora**.
- **Implicação para o Octryx:** Prompts e notificações de uma linha podem usar `send` + `\r` (com pequeno intervalo se necessário), e textos multilinha devem sempre usar *bracketed paste* seguido de `\r`.

### C14 — Detecção visual de estado
- **Status:** confirmado
- **Evidência:** Snapshots em `spikes/harness-probes/claude-code/evidence/`:
  - **Idle (`01_idle_120x40.txt`):** linha `❯` entre duas linhas horizontais `────`, seguida da barra de modo (`⏸ manual mode on` / `⏵⏵ auto mode on`).
  - **Diálogo de permissão (`04_permission_dialog.txt`):** bloco delimitado com título da tool (`Bash command`), comando, pergunta `Do you want to proceed?`, opções numeradas `❯ 1. Yes ... 4. No` e rodapé `Esc to cancel · Tab to amend`.
- **Implicação para o Octryx:** Embora hooks (`Stop`, `PermissionRequest`) sejam a fonte primária e mais confiável, o fallback visual para `pty-generic` / redundância consegue distinguir `Idle` vs `NeedsAttention` com padrões claros na tela.

### C15 — Conflito de teclas
- **Status:** confirmado (conflito em `Ctrl-o`; alternativas livres)
- **Evidência:** Em `probe-pty.probe`:
  - `key C-o` (`0x0f`) **disparou** o modo de transcript detalhado no Claude Code (`evidence/06_after_ctrl_o.txt`: `Showing detailed transcript · ctrl+o to toggle · ↑/↓ to scroll · v to open in vi`).
  - `key C-]` (`0x1d`, `evidence/07_after_ctrl_rbracket.txt`) e `key "C-\\"` (`0x1c`, `evidence/08_after_ctrl_backslash.txt`) não tiveram efeito visível nem conflito com o harness.
- **Implicação para o Octryx:** `Ctrl-o` **conflita diretamente** com um atalho muito usado do Claude Code (ver detalhes de tool calls). `Ctrl-]` é forte candidata a prefixo padrão alternativo (e `Ctrl-\` deve ser evitada no terminal do usuário por gerar `SIGQUIT` fora de raw mode).

### C16 — Permissões e sandbox
- **Status:** confirmado
- **Evidência:** `--help` expõe `--permission-mode` (`acceptEdits`, `auto`, `bypassPermissions`, `manual`, `dontAsk`, `plan`), `--tools`, `--allowedTools`, `--disallowedTools` e `--restricted`. Testado com sucesso:
  - `claude -p --permission-mode plan --tools "Read,Grep,Glob" --output-format json -- "responda apenas PLAN_OK"` → `"result":"PLAN_OK"`.
  - `claude -p --restricted --output-format json -- "responda apenas RESTRICTED_OK"` → `"result":"RESTRICTED_OK"` (remove ferramentas de execução de código/WebFetch e ignora settings de usuário/projeto/local).
- **Implicação para o Octryx:** Para o `Reviewer` só leitura, combinar `-p --output-format json --permission-mode plan --tools "Read,Grep,Glob"` (ou `--restricted --tools "Read,Grep,Glob"` com `--strict-mcp-config`) garante isolamento sólido sem capacidade de edição ou execução de shell.

### C17 — Herança de ambiente
- **Status:** confirmado
- **Evidência:** Com `OCTRYX_PROBE_TOKEN="probe-token-claude-123"` definido no processo pai, tanto o servidor MCP (`spikes/harness-probes/claude-code/out/mcp.jsonl`, `"OCTRYX_PROBE_TOKEN": "probe-token-claude-123"` e retorno da tool `"token_present": true`) quanto os hooks (`hooks.jsonl`, `"octryx_env": {"OCTRYX_PROBE_TOKEN": "probe-token-claude-123"}`) receberam a variável integralmente.
- **Implicação para o Octryx:** O Core pode injetar `OCTRYX_SESSION_TOKEN` no ambiente ao spawnar o `claude` (junto com `env_allow`), e o shim `octryx mcp` herdará o token diretamente.

### C18 — Autenticação
- **Status:** confirmado
- **Evidência:** Todos os testes com `claude -p` (inclusive `stream-json`, `--plugin-dir`, `--permission-mode plan`, `--restricted`) funcionaram diretamente usando o login OAuth/Keychain existente na máquina, sem exigir API key separada nem login adicional. Ressalva do `--help`: o modo `--bare` desativa leitura de OAuth/keychain (exigindo `ANTHROPIC_API_KEY`), portanto o Octryx **não** deve usar `--bare` quando depender da assinatura/login interativo do usuário.
- **Implicação para o Octryx:** Usuário autenticado previamente no `claude` já pode rodar lead, workers e reviewer `oneshot` sem configuração extra de chaves.

## Estratégia de adapter recomendada

- **Spawn (`interactive`, lead/worker):**
  - Gerar `--session-id <uuid>`, arquivo de settings por sessão (`--settings <tmp-settings.json>`) com hooks `SessionStart`, `UserPromptSubmit`, `PermissionRequest`, `Notification`, `Stop`, `SessionEnd`, `--mcp-config <tmp-mcp.json>` apontando para `octryx mcp`, e `--plugin-dir <tmp-plugin>` com os slash commands do Octryx.
  - Exportar `OCTRYX_SESSION_TOKEN` no ambiente filtrado (`env_allow`).
  - Se houver config global de prefixo em `Ctrl-]`, evitar `Ctrl-o` para não roubar o atalho de transcript do Claude Code.
- **Spawn (`oneshot`, reviewer):**
  - `claude -p --output-format json --permission-mode plan --tools "Read,Grep,Glob" --strict-mcp-config --no-session-persistence -- "<prompt>"` (e `--json-schema` para validar o veredito diretamente no harness).
- **Detecção de estado:**
  - Primária via hooks (`UserPromptSubmit` → `Busy`, `PermissionRequest` → `NeedsAttention`, `Stop` → `Idle`, `SessionEnd` → `Exited`).
  - Secundária via saída do processo e fallback visual na tela `vt100` (`Do you want to proceed?` / `Esc to cancel` → `NeedsAttention`; caixa `❯` ociosa → `Idle`).
- **Entrega de eventos:**
  - `Idle`: *bracketed paste* + `\r` com notificação curta (`[octryx] ... use read_inbox`).
  - `Busy`: carona em respostas das tools MCP + `wait_for_events` (ou enfileirar até `Stop` → `Idle`).
  - `NeedsAttention`: nunca injetar no PTY; escalar evento ao lead/humano.
- **Retomada:**
  - Usar `claude --resume <native_session_id>` (já conhecido desde o spawn via `--session-id`) combinando os mesmos flags por sessão (`--settings`, `--mcp-config`, `--plugin-dir`).

## Fontes

- Inspeção local: `claude --help`, `claude mcp --help`, `claude --version` (`2.1.329`)
- Probes locais reproduzíveis: `spikes/harness-probes/claude-code/`
- Documentação Claude Code (MCP timeout `MCP_TOOL_TIMEOUT`): https://code.claude.com/docs/en/mcp

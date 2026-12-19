# Antigravity CLI (`agy`) — Capacidades

- Versão testada: `1.5.13`
- Data: 2026-11-20
- Ambiente: macOS, PTY via `pty-probe` (`portable-pty` 0.9 + `vt100` 0.18, `TERM=xterm-256color`)

## Resumo

O `agy` possui excelente suporte a modos não interativos (`-p`, `json`, `stream-json` de entrada e saída, `--json-schema`, `--conversation`) e um servidor **ACP (`agy acp --stdio`) completo** que permite injetar `mcpServers` por sessão em `session/new`, transmitir chunks/chamadas de tool via `session/update` e interceptar pedidos de permissão via `session/request_permission`. Porém, o teste prático derrubou uma premissa da arquitetura: **`agy --settings` NÃO aceita `hooks` nem `mcpServers`** (aceita apenas chaves de `antigravity-cli/settings.json` como `permissions.allow`, `model`, `colorScheme`). Para injetar hooks (`hooks.json`), MCP (`mcp_config.json`) e skills **no modo CLI/PTY** sem tocar `~/.gemini/`, o mecanismo disponível é colocá-los em `.agents/` dentro do `git worktree` da sessão (excluídos via `.git/info/exclude`). No PTY, `Ctrl-o` **conflita** (expande/recolhe pensamentos e tool calls), enquanto `Ctrl-]` está livre.

## Garantias de não alteração de configuração global

- Nenhuma alteração foi feita em `~/.gemini/config/` ou `~/.gemini/antigravity-cli/settings.json` (verificado por timestamp `Nov 20 01:05`, anterior ao início da execução).
- Todos os testes usaram subprocessos separados (`agy -p`, `agy acp --stdio` ou `pty-probe`) — nunca a sessão do próprio worker — e o teste de `.agents/` rodou em diretório temporário isolado em `/tmp`.

## Capacidades

### C01 — Modo não interativo
- **Status:** confirmado
- **Evidência:** `agy -p "responda apenas OK" --output-format json` retornou exit code `0` e JSON: `{"conversation_id":"a390245c-c38b-4b6d-a39e-c4add6fe204f","status":"SUCCESS","response":"OK\n","duration_seconds":3.97,"num_turns":1,"usage":{...}}`. Atenção à sintaxe: `-p` recebe o prompt como valor da própria flag (`-p "..."`), diferente do `-p` booleano do `claude`.
- **Implicação para o Octryx:** Adequado para `Reviewer` em `oneshot` (combinado com `--mode plan` e `--json-schema`), lembrando da diferença de sintaxe do `-p`.

### C02 — Saída estruturada
- **Status:** confirmado
- **Evidência:** `agy -p "responda apenas OK" --output-format stream-json` emite NDJSON com:
  - `{"event":"init","conversation_id":"...","init":{"cwd":...,"tools":[...],"permission_mode":"request-review"}}`
  - `{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"user_input"}}`
  - `{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"OK"}}`
  - `{"event":"result","result":{"conversation_id":"...","status":"SUCCESS","response":"OK\n","num_turns":1,...}}`
- **Implicação para o Octryx:** `event == "result"` sinaliza fim da execução com status e resposta final.

### C03 — Entrada estruturada contínua
- **Status:** confirmado (duas vias: `agy acp` e `stream-json` input)
- **Evidência:**
  1. **`agy acp --stdio` (JSON-RPC 2.0):** testado via `probe-acp.py`. `initialize` expõe `protocolVersion: 1`, `agentInfo: {"name":"Antigravity ACP Server","version":"1.5.13"}`, `sessionCapabilities` (`resume`, `close`, `load`, `list`, `additionalDirectories`), `promptCapabilities` (`image`, `embeddedContext`). Em seguida:
     - `session/new` aceita `cwd` e `mcpServers` por sessão, retornando `sessionId` e lista de modelos;
     - `session/prompt` dispara streaming via notificações `session/update` (`available_commands_update`, `usage_update`, `session_info_update`, `agent_thought_chunk`, `agent_message_chunk`, `tool_call`, `tool_call_update`);
     - Pedidos de autorização chegam como RPC `session/request_permission` com opções tipadas (`allow_once`, `reject_once`) e o turno termina com resposta `{"result":{"stopReason":"end_turn","usage":{...}}}`.
  2. **`--input-format stream-json --output-format stream-json`:** testado com duas linhas `{"event":"user","message":{"role":"user","content":"responda apenas S1"}}` e `S2`; ambas rodaram na mesma `conversation_id` (`58383900-...`, `num_turns: 1` e `2`).
- **Implicação para o Octryx:** `agy acp` resolve simultaneamente `C03`, `C04`, `C06`, `C08`, `C14` e `C17` de forma estruturada (sem depender de hooks ou scraping), embora na v1 o requisito de **terminal visível** no PTY ainda exija rodar `agy` no PTY para observação humana direta (ou aguardar um front-end/TUI sobre ACP na Fase 6).

### C04 — MCP por sessão
- **Status:** parcial (confirmado via `agy acp`; no modo CLI requer plugin no worktree)
- **Evidência:**
  - `agy -p "OK" --settings '{"mcpServers":{}}'` falhou com `Error: --settings: unknown setting "mcpServers"`. `agy mcp add` escreve na config global (`~/.gemini/config/mcp_config.json`), sem flag `--mcp-config` na CLI.
  - **Alternativa 1 (`agy acp`):** `session/new` aceita `mcpServers` inline por sessão e executou `octryx_probe_ping` normalmente (`out/acp_mcp2.jsonl`).
  - **Alternativa 2 (CLI/PTY via `.agents/plugins/`):** um bundle em `<worktree>/.agents/plugins/octryx-probe/` (`plugin.json` + `mcp_config.json`) carregou o servidor `test_mcp_server.py` na sessão isolada em `/tmp` sem tocar `~/.gemini/`. Nota: em modo `-p` headless, chamadas MCP exigem `--settings '{"permissions":{"allow":["mcp(<server>_<plugin>/<tool>)"]}}'` (senão são auto-negadas).
- **Implicação para o Octryx:** Para `agy` rodando em PTY na v1, o adapter deve materializar o plugin mínimo do Octryx dentro do worktree da sessão em `.agents/plugins/octryx/` (listado em `.git/info/exclude` para não sujar o diff nem exigir alteração global) e liberar `permissions.allow` via `--settings` quando em modo não interativo.

### C05 — Settings e hooks por sessão
- **Status:** parcial (`--settings` suporta settings da CLI, mas **não** `hooks`)
- **Evidência:**
  - `agy -p "OK" --settings spikes/harness-probes/antigravity/settings-test.json` falhou com `Error: --settings: unknown setting "hooks"`.
  - `agy -p "..." --settings '{"permissions":{"allow":["mcp(*)"]}}'` funcionou (`PERM_SETTING_OK`), confirmando que `--settings` injeta chaves de `antigravity-cli/settings.json` por sessão.
  - Hooks em `.agents/hooks.json` dentro de um workspace em `/tmp` (`probe-workspace-hooks.sh`) funcionaram sem qualquer prompt de confiança e sem tocar `~/.gemini/`.
- **Implicação para o Octryx:** Corrige a premissa da `architecture.md` §9: não dá para injetar hooks no `agy` via `--settings`. O adapter deve escrever `.agents/hooks.json` no worktree do worker (ocultado em `.git/info/exclude`).

### C06 — Eventos de hook
- **Status:** confirmado (via `.agents/hooks.json`; não via `--settings`)
- **Evidência:** Testado em workspace isolado (`probe-workspace-hooks.sh` + `hook_recorder.py`, formato de `agy-customizations/docs/hooks.md`):
  - Eventos disponíveis: `SessionStart`, `PreInvocation`, `PostInvocation`, `PreToolUse` (com `matcher`), `PostToolUse` (com `matcher`), `Stop`.
  - Todos os payloads usam **camelCase** (`conversationId`, `hookEventName`, `cwd`, `transcriptPath`, `artifactDirectoryPath`, `modelName`, `lastUserInput`).
  - No teste (`out/hooks_ws.jsonl`), dispararam na sequência `SessionStart` → `PreInvocation` → `PreToolUse` → `PostToolUse` → `PostInvocation` → `PreInvocation` → `PreToolUse`.
  - Limitações documentadas (`hooks.md`): apenas `type: "command"`, execução síncrona, **sem evento nativo equivalente a `Notification` / `PermissionRequest`** (embora `PreToolUse` possa retornar `{"decision":"ask"}`).
- **Implicação para o Octryx:** `PreInvocation` → `Busy`, `Stop` → `Idle` (com `conversationId` no payload). Como não há hook de `PermissionRequest`, `NeedsAttention` no modo PTY precisa de detecção visual na tela (`Requesting permission for:` / `Run this command?`) — ou uso de ACP.

### C07 — Comandos customizados
- **Status:** parcial (via workspace `.agents/`, sem flag CLI dedicada)
- **Evidência:** `agy-customizations/SKILL.md` e `probe-workspace-hooks.sh`: `agy` descobre skills (`SKILL.md`), rules (`AGENTS.md`) e plugins em `.agents/` do workspace até a raiz git, não existindo flag como `--plugin-dir` na CLI.
- **Implicação para o Octryx:** Como cada worker do Octryx já tem seu próprio `git worktree`, o adapter pode gerar `.agents/plugins/octryx/skills/...` no worktree (ignorado via `.git/info/exclude`).

### C08 — Id de sessão nativo
- **Status:** confirmado
- **Evidência:** `conversation_id` (UUID) é retornado em `-p --output-format json`, no primeiro evento `init` do `stream-json`, em `session/new` do `agy acp`, no campo `conversationId` de todos os hooks (`hooks_ws.jsonl`) e em `_meta["antigravity.google/conversation_id"]` nas chamadas `tools/call` MCP (`acp_mcp2.jsonl`).
- **Implicação para o Octryx:** Captura imediata na primeira chamada MCP (`_meta.antigravity.google/conversation_id`) ou no hook `SessionStart` (`conversationId`).

### C09 — Retomada
- **Status:** confirmado
- **Evidência:** `agy -p "responda apenas RESUME_OK" --conversation a390245c-c38b-4b6d-a39e-c4add6fe204f --output-format json` retomou a conversa da C01 (`num_turns: 2`, `response: "RESUME_OK\n"`). Também possui `-c / --continue` (mais recente) e, no ACP, `session/load` e `session/resume`.
- **Implicação para o Octryx:** Retomada nativa da Fase 4 suportada com `agy --conversation <conversation_id>`.

### C10 — Timeout de tool MCP
- **Status:** parcial
- **Evidência:** Documentação de referência indica padrão de `60000` ms (60s) para comunicação MCP (`mcpServers.<name>.timeout` em milissegundos no `mcp_config.json`, configurável por servidor). Não foi executado teste de espera de 60s localmente.
- **Implicação para o Octryx:** Configurar `"timeout": 300000` no `mcp_config.json` do plugin/ACP ou manter `wait_for_events` abaixo de 60s (ex.: 45s).

### C11 — Mensagens durante o turno
- **Status:** confirmado
- **Evidência:** Teste em PTY (`probe-queue.probe`, `evidence/09_after_midturn_queue.txt`): enviado `"escreva 6 frases curtas numeradas sobre rust"` + `Enter`; após `1200ms` (em geração), enviado `"responda apenas AGY_QUEUE_OK"` + `Enter`. O `agy` concluiu a primeira resposta e processou imediatamente a segunda mensagem, exibindo `AGY_QUEUE_OK`.
- **Implicação para o Octryx:** Assim como no Claude Code, digitação durante o turno no PTY é enfileirada; ainda assim, a entrega preferencial em `Busy` continua sendo via carona MCP/hooks para não interferir na interface caso o humano digite.

### C12 — Comportamento no PTY
- **Status:** confirmado
- **Evidência:** Testado via `pty-probe` (`probe-pty.probe`, snapshots em `evidence/`):
  - `120x40` (`01_idle_120x40.txt`) e `80x24` (`02_resized_80x24.txt`) renderizam com layout, banner, caixa de prompt `>` e barra de modo/modelo alinhados.
  - `resize 80 24` e volta para `120 40` reajustam sem corrupção.
  - **Alternate screen:** `raw.log` contém `\x1b[?1049h` e `\x1b[?1049l`.
- **Implicação para o Octryx:** Requer `vt100` completo (com alternate grid) e redesenho via `state_formatted()` na troca de sessão do mux.

### C13 — Injeção de texto
- **Status:** confirmado
- **Evidência:** Em `probe-pty.probe`:
  - `send` + `key Enter` (`\r`) submete o prompt normalmente.
  - `paste "linha1\nlinha2"` (*bracketed paste*) inseriu as duas linhas no prompt (`evidence/03_after_multiline_paste.txt`: `> linha1\n  linha2`) sem submeter antes do `Enter`.
- **Implicação para o Octryx:** Usar *bracketed paste* + `\r` ao injetar notificações no estado `Idle`.

### C14 — Detecção visual de estado
- **Status:** confirmado
- **Evidência:** Snapshots em `spikes/harness-probes/antigravity/evidence/`:
  - **Idle (`01_idle_120x40.txt`, `05_after_cancel_perm.txt`):** caixa `>` vazia delimitada por linhas `────` e rodapé `? for shortcuts  <mode> · <model>`.
  - **NeedsAttention (`04_permission_dialog.txt`):** bloco `Requesting permission for:`, `Run this command?`, opções numeradas `> 1. Yes, run command ... 4. No, cancel` e rodapé `↑/↓ Navigate · tab Amend · ctrl+g edit/expand command` / `esc to cancel`.
- **Implicação para o Octryx:** Padrões visuais claros para detectar `NeedsAttention` na tela `vt100` quando rodando no PTY (suprindo a ausência de hook `PermissionRequest`).

### C15 — Conflito de teclas
- **Status:** confirmado (conflito em `Ctrl-o`; alternativas livres)
- **Evidência:** Em `probe-pty.probe`:
  - `key C-o` (`0x0f`) **disparou ação no `agy`** (`evidence/06_after_ctrl_o.txt`: alternou `(ctrl+o to expand)` para `(ctrl+o to collapse)` expandindo o bloco de pensamento `Thought for 2s` e `Bash(...)`).
  - `key C-]` (`0x1d`, `evidence/07_after_ctrl_rbracket.txt`) e `key "C-\\"` (`0x1c`, `evidence/08_after_ctrl_backslash.txt`) não tiveram nenhum efeito colateral.
- **Implicação para o Octryx:** `Ctrl-o` conflita nos **três** harnesses (`claude`, `codex`, `agy`). `Ctrl-]` está livre nos três!

### C16 — Permissões e sandbox
- **Status:** confirmado
- **Evidência:** `agy --help` expõe `--mode` (`accept-edits`, `auto`, `plan`) e `--sandbox` (`Run in a sandbox with terminal restrictions enabled`). Testado `agy -p "responda apenas PLAN_OK" --mode plan --output-format json` → `PLAN_OK`. Em modo interativo `--mode accept-edits`, comandos shell não seguros exigem aprovação explícita (`04_permission_dialog.txt`).
- **Implicação para o Octryx:** Para `Reviewer` só leitura, usar `agy -p "<prompt>" --mode plan --sandbox --output-format json` (com `--json-schema` para validar o veredito).

### C17 — Herança de ambiente
- **Status:** confirmado
- **Evidência:** Testado nos dois caminhos com `OCTRYX_PROBE_TOKEN`:
  - Via `.agents/plugins/` (`mcp_ws.jsonl`, `hooks_ws.jsonl`): tanto o servidor MCP quanto os hooks herdaram `OCTRYX_PROBE_TOKEN: "probe-token-agy-ws-123"`.
  - Via `agy acp --stdio` (`acp_mcp2.jsonl`): `session/new` permite passar `env` explícito no `mcpServers` e `test_mcp_server.py` recebeu `OCTRYX_PROBE_TOKEN: "probe-token-agy-acp-123"`.
- **Implicação para o Octryx:** `OCTRYX_SESSION_TOKEN` chega nativamente ao `octryx mcp` e aos hooks do `agy` sem necessidade de allowlist extra.

### C18 — Autenticação
- **Status:** confirmado
- **Evidência:** Todos os testes (`agy -p`, `agy acp --stdio`, `agy` no PTY) funcionaram diretamente com a autenticação Google existente em `~/.gemini/` (`oauth_creds.json` / `google_accounts.json`), sem solicitar login interativo.
- **Implicação para o Octryx:** Pronto para uso após login prévio do usuário no `agy`.

## Estratégia de adapter recomendada

- **Spawn (`interactive`, lead/worker em PTY na v1):**
  - **Worker:** no worktree da sessão, gerar `.agents/hooks.json` (`SessionStart`, `PreInvocation`, `Stop`) e `.agents/plugins/octryx/` (`plugin.json`, `mcp_config.json` apontando para `octryx mcp` com `"timeout": 300000`, `skills/` com `/dispatch`, `/ask` etc.), registrando `.agents/` em `.git/info/exclude` do worktree para não sujar o git nem alterar `~/.gemini/`.
  - **Lead (no repo principal):** se não quiser escrever `.agents/` no repo principal nem alterar `~/.gemini/`, o lead no `agy` pode rodar via `agy acp --stdio` no futuro ou com `.agents/` temporário em `.git/info/exclude` (removido no `/end` / cleanup) — decisão a destacar na matriz (TASK-006).
  - Passar `OCTRYX_SESSION_TOKEN` no ambiente do processo.
- **Spawn (`oneshot`, reviewer):**
  - `agy -p "<prompt>" --mode plan --sandbox --output-format json --json-schema <verdict_schema.json>`
- **Detecção de estado:**
  - `PreInvocation` → `Busy`, `Stop` → `Idle`, `SessionStart` → captura `conversationId`.
  - `NeedsAttention`: detecção visual na tela `vt100` (`Requesting permission for:` / `Run this command?` / `esc to cancel`), já que não há hook dedicado de permissão.
- **Entrega de eventos:**
  - `Idle`: *bracketed paste* + `\r`.
  - `Busy`: carona MCP + `wait_for_events` (ou enfileirar até `Stop`).
  - `NeedsAttention`: não injetar; escalar.
- **Retomada:**
  - `agy --conversation <conversation_id>` (capturado via hook `SessionStart` ou `_meta["antigravity.google/conversation_id"]` no MCP).
- **Caminho estruturado (Fase 6):** `agy acp --stdio` já entrega tudo sem scraping (MCP por sessão em `session/new`, `session/update`, `session/request_permission`).

## Fontes

- Inspeção local: `agy --help`, `agy acp --help`, `agy mcp --help`, `agy plugin --help`, `agy --version` (`1.5.13`)
- Documentação embutida local: `~/.gemini/antigravity-cli/builtin/skills/agy-customizations/docs/` (`hooks.md`, `mcp_servers.md`, `plugins.md`, `json_configs.md`) e `antigravity_guide/references/cli.md`
- Probes locais reproduzíveis: `spikes/harness-probes/antigravity/`

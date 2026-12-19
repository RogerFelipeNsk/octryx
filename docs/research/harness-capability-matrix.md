# Matriz Consolidada de Capacidades dos Harnesses

Consolidação empírica da Fase 0 para os três harnesses-alvo do Octryx:

- **Claude Code** (`claude` `2.1.329`) — [relatório completo](harness-claude-code.md)
- **Codex CLI** (`codex` `0.169.0`) — [relatório completo](harness-codex.md)
- **Antigravity CLI** (`agy` `1.5.13`) — [relatório completo](harness-antigravity.md)

Status padronizados: `confirmado` · `parcial` · `nao_suportado` · `nao_verificado`.

---

## 1. Matriz comparativa C01–C18

| ID | Capacidade | Claude Code (`2.1.329`) | Codex CLI (`0.169.0`) | Antigravity (`1.5.13`) |
| --- | --- | --- | --- | --- |
| C01 | Modo não interativo | [`confirmado`](harness-claude-code.md#c01--modo-não-interativo) (`-p --output-format json`) | [`confirmado`](harness-codex.md#c01--modo-não-interativo) (`codex exec --json`) | [`confirmado`](harness-antigravity.md#c01--modo-não-interativo) (`-p "..." --output-format json`) |
| C02 | Saída estruturada | [`confirmado`](harness-claude-code.md#c02--saída-estruturada) (`json`, `stream-json`) | [`confirmado`](harness-codex.md#c02--saída-estruturada) (`--json` NDJSON, `--output-schema`) | [`confirmado`](harness-antigravity.md#c02--saída-estruturada) (`json`, `stream-json`) |
| C03 | Entrada estruturada contínua | [`confirmado`](harness-claude-code.md#c03--entrada-estruturada-contínua) (`--input-format stream-json`) | [`confirmado`](harness-codex.md#c03--entrada-estruturada-contínua) (`codex app-server` JSON-RPC) | [`confirmado`](harness-antigravity.md#c03--entrada-estruturada-contínua) (`agy acp --stdio` e `stream-json`) |
| C04 | MCP por sessão | [`confirmado`](harness-claude-code.md#c04--mcp-por-sessão) (`--mcp-config --strict-mcp-config`) | [`confirmado`](harness-codex.md#c04--mcp-por-sessão) (`-c mcp_servers.*`, requer `approval_mode`) | [`parcial`](harness-antigravity.md#c04--mcp-por-sessão) (`acp session/new` ou `.agents/plugins/`) |
| C05 | Settings e hooks por sessão | [`confirmado`](harness-claude-code.md#c05--settings-e-hooks-por-sessão) (`--settings`) | [`parcial`](harness-codex.md#c05--settings-e-hooks-por-sessão) (`-c notify`, `hooks.json` pede trust) | [`parcial`](harness-antigravity.md#c05--settings-e-hooks-por-sessão) (`--settings` rejeita `hooks`; `.agents/hooks.json` ok) |
| C06 | Eventos de hook | [`confirmado`](harness-claude-code.md#c06--eventos-de-hook) (`SessionStart`, `UserPromptSubmit`, `PermissionRequest`, `Stop`, `SessionEnd`) | [`parcial`](harness-codex.md#c06--eventos-de-hook) (`notify` `agent-turn-complete`; `hooks.json` requer trust) | [`confirmado`](harness-antigravity.md#c06--eventos-de-hook) (`SessionStart`, `PreInvocation`, `Pre/PostToolUse`, `Stop`) |
| C07 | Comandos customizados | [`confirmado`](harness-claude-code.md#c07--comandos-customizados) (`--plugin-dir`) | [`parcial`](harness-codex.md#c07--comandos-customizados) (`$CODEX_HOME/skills` ou `.agents/skills`) | [`parcial`](harness-antigravity.md#c07--comandos-customizados) (`.agents/plugins/.../skills` no workspace) |
| C08 | Id de sessão nativo | [`confirmado`](harness-claude-code.md#c08--id-de-sessão-nativo) (`--session-id` + hooks + `init`) | [`confirmado`](harness-codex.md#c08--id-de-sessão-nativo) (`notify`, `thread.started`, `_meta` MCP) | [`confirmado`](harness-antigravity.md#c08--id-de-sessão-nativo) (`hooks`, `init`, `acp`, `_meta` MCP) |
| C09 | Retomada | [`confirmado`](harness-claude-code.md#c09--retomada) (`--resume <id>`, `-c`) | [`confirmado`](harness-codex.md#c09--retomada) (`codex resume <id>`, `--last`) | [`confirmado`](harness-antigravity.md#c09--retomada) (`--conversation <id>`, `-c`, `acp`) |
| C10 | Timeout de tool MCP | [`parcial`](harness-claude-code.md#c10--timeout-de-tool-mcp) (docs: ~28h, `MCP_TOOL_TIMEOUT`) | [`parcial`](harness-codex.md#c10--timeout-de-tool-mcp) (padrão 60s, `-c tool_timeout_sec`) | [`parcial`](harness-antigravity.md#c10--timeout-de-tool-mcp) (docs: 60s, `timeout` em ms no `mcp_config.json`) |
| C11 | Mensagens durante o turno | [`confirmado`](harness-claude-code.md#c11--mensagens-durante-o-turno) (enfileira no TUI) | [`confirmado`](harness-codex.md#c11--mensagens-durante-o-turno) (`codex queue --thread`) | [`confirmado`](harness-antigravity.md#c11--mensagens-durante-o-turno) (enfileira no TUI) |
| C12 | Comportamento no PTY | [`confirmado`](harness-claude-code.md#c12--comportamento-no-pty) (80x24/120x40, resize ok, alt screen) | [`confirmado`](harness-codex.md#c12--comportamento-no-pty) (alt screen, `OSC 7501` completo, `CSI 6 n` no resize) | [`confirmado`](harness-antigravity.md#c12--comportamento-no-pty) (80x24/120x40, resize ok, alt screen) |
| C13 | Injeção de texto | [`confirmado`](harness-claude-code.md#c13--injeção-de-texto) (*bracketed paste* + `\r`) | [`confirmado`](harness-codex.md#c13--injeção-de-texto) (*bracketed paste* + `\r`) | [`confirmado`](harness-antigravity.md#c13--injeção-de-texto) (*bracketed paste* + `\r`) |
| C14 | Detecção visual de estado | [`confirmado`](harness-claude-code.md#c14--detecção-visual-de-estado) (`❯` ocioso, `Do you want to proceed?`) | [`confirmado`](harness-codex.md#c14--detecção-visual-de-estado) (`OSC 7501` primário + `› Ask Codex...` / `Would you like to run...` fallback) | [`confirmado`](harness-antigravity.md#c14--detecção-visual-de-estado) (`>` ocioso, `Requesting permission for:`) |
| C15 | Conflito de teclas | [`confirmado`](harness-claude-code.md#c15--conflito-de-teclas) (**`Ctrl-o` conflita**; `C-]`, `C-\` livres) | [`confirmado`](harness-codex.md#c15--conflito-de-teclas) (**`Ctrl-o` conflita**; `C-]`, `C-\` livres) | [`confirmado`](harness-antigravity.md#c15--conflito-de-teclas) (**`Ctrl-o` conflita**; `C-]`, `C-\` livres) |
| C16 | Permissões e sandbox | [`confirmado`](harness-claude-code.md#c16--permissões-e-sandbox) (`--permission-mode plan`, `--restricted`, `--tools`) | [`confirmado`](harness-codex.md#c16--permissões-e-sandbox) (`-s read-only`, `-a on-request`, `--output-schema`) | [`confirmado`](harness-antigravity.md#c16--permissões-e-sandbox) (`--mode plan`, `--sandbox`, `--json-schema`) |
| C17 | Herança de ambiente | [`confirmado`](harness-claude-code.md#c17--herança-de-ambiente) (herda `OCTRYX_*` direto) | [`parcial`](harness-codex.md#c17--herança-de-ambiente) (filtra por padrão; exige `env_vars=[...]`) | [`confirmado`](harness-antigravity.md#c17--herança-de-ambiente) (herda direto em `.agents/` e `env` no ACP) |
| C18 | Autenticação | [`confirmado`](harness-claude-code.md#c18--autenticação) (login existente, sem `--bare`) | [`confirmado`](harness-codex.md#c18--autenticação) (`~/.codex/auth.json`) | [`confirmado`](harness-antigravity.md#c18--autenticação) (`~/.gemini/oauth_creds.json`) |

---

## 2. Decisões por peça crítica do Octryx

### 2.1 Detecção de estado (`Idle`, `Busy`, `NeedsAttention`, `Exited`)

| Harness | Fonte primária | Fonte secundária / fallback | Pontos de atenção |
| --- | --- | --- | --- |
| **Claude Code** | Hooks via `--settings`: `UserPromptSubmit` (`Busy`), `PermissionRequest`/`Notification` (`NeedsAttention`), `Stop` (`Idle`), `SessionEnd` (`Exited`). | Exit do processo + regex no `vt100` (`Do you want to proceed?` / `Esc to cancel`). | Mais determinístico dos três; `Stop` e `PermissionRequest` cobrem todos os estados sem scraping. |
| **Codex CLI** | **OSC 7501** no fluxo do PTY: `state=working:app=codex` (`Busy`), **`state=blocked:app=codex:kind=permission`** (`NeedsAttention`), `state=idle` / `state=done` (`Idle`), `state=clear` (reset na saída). | `-c notify=[...]` (`agent-turn-complete`) para confirmação de fim de turno + exit do processo; regex no `vt100` apenas como fallback para `NeedsAttention` (`Would you like to run the following command?` / `Press enter to confirm or esc to cancel`). | Cobre os três estados pelo próprio fluxo do PTY, sem precisar de `hooks.json` (que exige trust interativo). `notify` dispara também para o sub-thread de título automático; filtrar pelo `thread-id` principal. |
| **Antigravity (`agy`)** | Hooks via `.agents/hooks.json` no worktree: `PreInvocation` (`Busy`), `Stop` (`Idle`, `terminationReason`), `SessionStart`. *(Ou `session/request_permission` + `session/prompt` result se via ACP.)* | Regex no `vt100` para `NeedsAttention` (`Requesting permission for:` / `Run this command?`). | Não há hook de `PermissionRequest` no `hooks.json`; no PTY, `NeedsAttention` depende de leitura da tela `vt100`. |

### 2.2 Entrega de eventos ao agente

- **Em `Idle` (todos os harnesses):** *bracketed paste* (`ESC[200~...ESC[201~`) + `\r` (`Enter`) funciona de forma idêntica e segura nos três TUIs sem risco de quebra de linha prematura.
  - *Detalhe Codex:* não enviar imediatamente após `SIGWINCH` se o terminal não responder `CSI 6 n`, ou responder `CSI 6 n` a partir do `vt100` no `octryx-pty`.
- **Em `Busy`:**
  - **Claude Code:** carona em respostas das tools MCP + `wait_for_events`; opcionalmente o TUI também enfileira texto digitado durante o turno.
  - **Codex CLI:** **`codex queue --thread <thread_id> --message "[octryx] ..."`** permite entrega fora-de-banda limpa enquanto `Busy`, além da carona MCP.
  - **Antigravity (`agy`):** carona MCP + `wait_for_events` (o TUI também enfileira texto durante o turno, mas carona evita ruído visual).
- **Em `NeedsAttention` / `TakenOver`:** nunca injetar no PTY em nenhum harness; reter na fila do inbox e escalar `NeedsAttention`.

### 2.3 Injeção por sessão (MCP, hooks, comandos) sem alterar config global

| Harness | MCP por sessão | Hooks por sessão | Comandos / Skills por sessão | Token de sessão (`OCTRYX_SESSION_TOKEN`) |
| --- | --- | --- | --- | --- |
| **Claude Code** | `--mcp-config <json> --strict-mcp-config` | `--settings <json>` | `--plugin-dir <dir>` | Herdado automaticamente |
| **Codex CLI** | `-c mcp_servers.octryx.*` (+ `approval_mode="approve"`) | `-c notify=[...]` + **OSC 7501** *(sem `hooks.json` interativo)* | `$CODEX_HOME/skills/` temporário *(opção a validar)* ou `.agents/skills/` no worktree | **Exige** `-c 'mcp_servers.octryx.env_vars=["OCTRYX_SESSION_TOKEN"]'` |
| **Antigravity (`agy`)** | `.agents/plugins/octryx/mcp_config.json` no worktree (ou `acp session/new`) | `.agents/hooks.json` no worktree *(NÃO funciona via `--settings`)* | `.agents/plugins/octryx/skills/` no worktree | Herdado automaticamente |

---

## 3. Respostas às questões em aberto (`architecture.md` §21)

Referência: [`architecture.md` §21](../architecture.md#21-questões-em-aberto).

1. **Quanto cada harness expõe de estado (hooks, notify, protocolo)? Define quanto dependemos de leitura de tela.**
   - **Resolvida.**
   - *Claude Code* expõe 100% dos estados por hooks (`UserPromptSubmit`, `PermissionRequest`, `Stop`, `SessionEnd`), tornando leitura de tela apenas fallback.
   - *Codex* expõe todos os três estados no próprio fluxo do PTY via **OSC 7501** (`state=working:app=codex` → `Busy`, `state=blocked:app=codex:kind=permission` → `NeedsAttention`, `state=idle`/`state=done` → `Idle` e `state=clear` no encerramento — observado em `spikes/harness-probes/codex/out/pty_r2/raw.log`, `timeline.jsonl` e [`osc7501_timeline.txt`](../../spikes/harness-probes/codex/evidence/osc7501_timeline.txt)), complementado por `notify` (filtrando `thread-id`). Com isso, não depende de `hooks.json` nem de leitura de tela como fonte primária (regex no `vt100` permanece só como fallback).
   - *Antigravity* expõe `Busy`/`Idle` por `.agents/hooks.json` (`PreInvocation`/`Stop`), mas não tem hook de permissão, dependendo de leitura de tela para `NeedsAttention` no modo PTY.
2. **O ACP pode ser o protocolo comum para os harnesses que o suportam?**
   - **Parcialmente resolvida (inviável como protocolo único na v1; excelente na Fase 6).**
   - `agy acp --stdio` implementa ACP v1 completo (`session/new` com `mcpServers`, `session/update`, `session/request_permission`). Porém `claude` usa `stream-json` próprio e `codex` usa `codex app-server` (JSON-RPC próprio, não ACP). Além disso, rodar via ACP puro remove a TUI nativa no terminal visível (princípio D6 na v1). ACP cabe muito bem como backend estruturado opcional na Fase 6.
3. **Timeout de tool MCP de cada harness e o impacto no `wait_for_events`.**
   - **Resolvida (com base em testes de config + documentação oficial).**
   - Claude Code: padrão ~28h (`100_000_000` ms), configurável via `MCP_TOOL_TIMEOUT` ou `"timeout"` no MCP config.
   - Codex: padrão **60s**, configurável via `-c 'mcp_servers.<id>.tool_timeout_sec=300'`.
   - Antigravity: padrão **60s** (`60000` ms), configurável via `"timeout"` em ms no `mcp_config.json`.
   - *Impacto:* Se `wait_for_events` usar timeout padrão de **45s** (abaixo dos 60s), funciona em todos os três mesmo sem override; configurando `300s` por sessão nos três adapters, evita-se churn de reconexão/rechamada.
4. **Cada harness permite injetar slash commands por sessão, ou alguns exigem instalar arquivos (no projeto ou no home)?**
   - **Resolvida.**
   - *Claude Code:* 100% por flag CLI (`--plugin-dir <tmp>`), sem tocar o projeto nem o home.
   - *Codex:* sem flag CLI dedicada; exige diretório em `$CODEX_HOME/skills/` (possível sem tocar `~/.codex/` usando `CODEX_HOME` temporário por sessão com symlink para `auth.json`) ou `.agents/skills/` no worktree.
   - *Antigravity:* exige arquivos em `.agents/plugins/.../skills/` (ou `.agents/skills/`) no workspace/worktree. Para workers em worktree isolado, isso é limpo usando `.git/info/exclude`; para o **lead no repo principal**, requer atenção (ver §4 e §6).
5. **Como capturar o id de sessão nativo de cada harness para a retomada?**
   - **Resolvida.**
   - *Claude Code:* o Core pode **definir** o UUID no spawn com `--session-id <uuid>` (e confirmar via payload de qualquer hook).
   - *Codex:* vem em `notify` (`argv[1]` -> `"thread-id"`) e em toda chamada MCP (`_meta.x-codex-turn-metadata.thread_id`).
   - *Antigravity:* vem em todo hook (`conversationId` em camelCase) e em toda chamada MCP (`_meta["antigravity.google/conversation_id"]`).
6. **A tecla de prefixo padrão (`Ctrl-o`) conflita com atalhos de algum harness suportado?**
   - **Resolvida (`Ctrl-o` conflita em TODOS os três harnesses!).**
   - `claude`: alterna transcript detalhado (`ctrl+o to toggle`).
   - `codex`: copia última mensagem para o clipboard (`Copied last message to clipboard`).
   - `agy`: expande/recolhe pensamentos e tool calls (`ctrl+o to expand`).

---

## 4. Riscos e lacunas descobertos (e plano B)

1. **`agy --settings` não aceita `hooks` nem `mcpServers`:**
   - *Risco:* o desenho da §9 assumia `--settings` com JSON inline para `agy` igual ao `claude`. Para um **worker** (que tem `git worktree` próprio), gerar `.agents/hooks.json` e `.agents/plugins/octryx/` com `.git/info/exclude` funciona perfeitamente. Mas para o **lead rodando no `agy` no repositório principal**, criar `.agents/` no repo principal pode colidir com arquivos do próprio usuário ou vazar para ferramentas que leem `.agents/` sem olhar git.
   - *Plano B:* se o lead for `agy`, criar `.agents/plugins/octryx/` e `.agents/hooks.json` registrando em `.git/info/exclude` (com cleanup ao encerrar/pausar) **ou** oferecer suporte a `agy acp --stdio` com uma TUI simples de visualização no launcher.
2. **Codex `hooks.json` e diálogo `Trust this folder?`:**
   - *Risco:* no Codex 0.169.0, `-c projects."<path>".trust_level="trusted"` não suprimiu o prompt `Folder access: Trust this folder?` na TUI, e usar `hooks.json` novo dispara o modal bloqueante `Hooks need review`.
   - *Plano B:* não depender de `hooks.json` no Codex na v1 — usar **OSC 7501** completo (`working`, `blocked:kind=permission`, `idle`, `done`, `clear`) como fonte primária de estado + `-c notify=[...]` (com regex `vt100` só como fallback para `NeedsAttention`). Preferir `-c` sempre que suficiente; se adotar `CODEX_HOME` temporário com symlink read-only para `~/.codex/auth.json` para worktrees efêmeros, validar antes permissões (`0700`), limpeza garantida e exposição da credencial.
3. **Codex filtrando variáveis de ambiente de servidores MCP:**
   - *Risco:* `OCTRYX_SESSION_TOKEN` é removido por padrão no processo `octryx mcp` lançado pelo Codex.
   - *Plano B:* obrigatório configurar `-c 'mcp_servers.octryx.env_vars=["OCTRYX_SESSION_TOKEN"]'` e `approval_mode="approve"` por tool do Octryx.
4. **Codex enviando `CSI 6 n` após `SIGWINCH` / startup:**
   - *Risco:* quando a sessão está em background (sem cliente real conectado em `attach`), ninguém responde `\x1b[6n`, causando atraso de ~2s após `resize` e possível descarte de input enviado logo em seguida.
   - *Plano B:* em `octryx-pty`, detectar `CSI 6 n` (`\x1b[6n`) quando não houver cliente conectado e responder com a posição do cursor do `vt100` (`\x1b[<row>;<col>R`).
5. **`Reviewer` no `codex exec` com MCP:**
   - *Risco:* em `codex exec`, qualquer tool MCP sem `approval_mode="approve"` falha imediatamente porque a policy padrão é `never`.
   - *Plano B:* o `Reviewer` na v1 não usa MCP (princípio §10); manter `-s read-only --ephemeral --output-schema` sem tools de escrita.
6. **Timeouts longos de MCP (C10) e eventos `Notification` do Claude Code:**
   - *Lacuna:* os timeouts de 60s (Codex/Antigravity) e ~28h (Claude) foram validados por documentação e configuração aceita, sem teste de corte de 60s em tempo real.
   - *Plano B:* manter timeout de `wait_for_events` ≤ 45s por padrão e configurar `300s` por sessão nos três adapters.

---

## 5. Recomendação de tecla de prefixo padrão (C15)

**Recomendação: trocar o padrão de `Ctrl-o` (`C-o`) para `Ctrl-]` (`C-]`, byte `0x1d`).**

- `Ctrl-o` (`0x0f`) conflita diretamente com atalhos nativos e frequentes nos **três** harnesses testados (`claude`, `codex` e `agy`).
- `Ctrl-\` (`0x1c`) não conflitou dentro das TUIs em raw mode, mas no macOS/Unix é o caractere padrão de `QUIT` (`SIGQUIT` com core dump) na disciplina de linha do terminal; qualquer instante fora de raw mode (ou erro no wrapper) encerraria o launcher abruptamente.
- **`Ctrl-]` (`0x1d`)** está livre nos três harnesses (snapshots `07_after_ctrl_rbracket.txt` de cada relatório), não gera sinal POSIX no terminal e tem precedência histórica consagrada como tecla de escape em multiplexadores/telnet (`telnet` escape character). Manter `prefix_key` configurável em `octryx.toml`.

---

## 6. Propostas para a arquitetura

*(Este documento não altera [`architecture.md`](../architecture.md); itens abaixo ficam para decisão do lead.)*

1. **§12 / §17 — Trocar prefixo padrão de `Ctrl-o` para `Ctrl-]`:** atualizar `[ui] prefix_key = "C-]"` e as tabelas de atalhos da §12 (`Ctrl-] 0`, `Ctrl-] 1..9`, `Ctrl-] l`, `Ctrl-] Ctrl-]`).
2. **§9 — Corrigir tabela de detecção de estado / injeção por sessão:**
   - Remover a afirmação de que `agy` aceita hooks/MCP via `--settings` com JSON inline; registrar que `agy` usa `.agents/hooks.json` e `.agents/plugins/octryx/` no worktree (via `.git/info/exclude`), ou `agy acp` na Fase 6.
   - Adicionar **OSC 7501** como fonte primária completa (`state=working:app=codex` → `Busy`, `state=blocked:app=codex:kind=permission` → `NeedsAttention`, `state=idle`/`state=done` → `Idle`, `state=clear` no encerramento) para o adapter do `codex`, acompanhado de `notify` filtrado por `thread-id` e regex `vt100` apenas como fallback.
   - Documentar que o adapter do `codex` deve passar `mcp_servers.octryx.env_vars=["OCTRYX_SESSION_TOKEN"]` e `approval_mode="approve"` nas tools do Octryx (e que `CODEX_HOME` temporário com symlink de `auth.json` é opção secundária sujeita a validação de segurança).
3. **§9 / §18 (`octryx-pty`) — Resposta automática a `CSI 6 n`:** quando a sessão PTY estiver em background (sem cliente em `attach`), responder a `\x1b[6n` usando o cursor do `vt100` para evitar travas de 2s no `codex` após `resize`.
4. **§10 — `wait_for_events` timeout e overrides de MCP:** padronizar o timeout de cada chamada `wait_for_events` em `45s` (abaixo do padrão de 60s do Codex e do Antigravity) e configurar timeout do servidor MCP para `300s` por sessão nos três adapters.
5. **§12 (`octryx agy` como lead no repo principal):** decidir se o launcher materializa `.agents/` temporariamente via `.git/info/exclude` no repo principal ou se `agy` como lead recomenda modo ACP / aviso ao usuário.

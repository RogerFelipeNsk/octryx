# octryx-adapters

Plano de spawn por sessão e detecção de estado dos harnesses (Claude Code, Codex, Antigravity, Kiro e um adapter genérico). Os tipos compartilhados com o PTY vivem em `octryx_core::session`. O daemon conecta o PTY, os hooks e o barramento de eventos.

`adapter_for_harness` resolve id canônico ou alias (`claude`, `agy`, `kiro`...); `pty-generic` e ids desconhecidos devolvem `None`, e o hook usa o padrão (nada no stdout/stderr, código 0). `reduced_protection` avisa quando o usuário passa flags que reduzem a proteção (`--yolo`, `--dangerously-skip-permissions`, `--permission-mode bypassPermissions`, `--trust-all-tools`, sandbox `danger-full-access` do Codex).

## Peças

| Tipo | Papel |
| --- | --- |
| `SessionSpec` | O que o Core já sabe: ids, worktree, `session_dir`, binário, nome da variável do token, timeout MCP (padrão 300s) |
| `SpawnPlan` | Programa, args, ambiente explícito, arquivos e padrões de `.git/info/exclude`. Sem I/O |
| `materialize` / `cleanup` | Grava os arquivos e o exclude; na limpeza apaga só o que tem marcador da sessão |
| `Adapter` | `prepare`, `detector`, checagem de versão do cliente |
| `StateDetector` | `on_output`, `on_osc`, `on_screen`, `on_hook`, `on_silence`, `on_exit` |
| `parse_hook` | Normaliza o stdin de `octryx hook <harness> <evento>` |
| `replay` | Aplica um fixture JSONL num detector |

`Deduping` (usado por `detector()`) não entrega o mesmo **estado** duas vezes seguidas (G6): fonte e detalhe diferentes não reabrem o evento. O fixture do Codex (`idle` / `done` / `notify` em sequência) vira um único `Idle`.

## Marcador no worktree (F6)

Arquivo do Octryx dentro do repositório leva uma destas formas, com o id da sessão:

```json
{"_octryx": "<session-id>"}
```

```
# _octryx: <session-id>
```

`materialize` recusa sobrescrever um arquivo que não tenha esse marcador. `cleanup` apaga só arquivos do plano que ainda têm o marcador e retira o bloco que acrescentou em `.git/info/exclude` (também quando `.git` é um arquivo `gitdir:` de worktree ligado). Exceção: se o `workdir` de uma sessão `lead` está fora de qualquer repositório (nenhum `.git` no diretório nem nos ancestrais), `materialize` não escreve exclude, não cria metadados Git e não escolhe um repositório filho, porque essa pasta pode agrupar vários repositórios independentes. Em subpasta de um repositório, ou com `.git` inacessível, o exclude continua obrigatório e o erro `GitDirNotFound` sobe. `cleanup` ignora `GitDirNotFound`. O bloco fica entre `# BEGIN octryx <session-id>` e `# END octryx <session-id>`.

## Adapter `pty-generic`

Regex de prompt sobre o texto da tela; regex de permissão só nas últimas 8 linhas **ou** na região do cursor (um "Allow?" que ficou no histórico acima do novo prompt não prende `NeedsAttention`). Mais um limiar de silêncio:

- região do cursor/rodapé com a regex de permissão → `NeedsAttention` (o silêncio não sai desse estado)
- tela com a regex de prompt → `Idle`
- saída não vazia, ou tela sem prompt → `Busy`
- silêncio maior ou igual ao limiar → `Idle`
- exit do processo → `Exited`

Não há versão pinada na Fase 0: `check_version` não emite aviso.

## Adapter `claude-code`

`prepare` não escreve no worktree. Em `session_dir` ficam `claude-settings.json` (hooks `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `Notification`, `Stop`, `StopFailure`, `SessionEnd` chamando `<octryx_bin> hook claude-code <Evento>`), `mcp.json` (servidor `octryx`, timeout em milissegundos) e `plugin/` com `/dispatch`, `/ask`, `/status`, `/pause` e `/end`. Os argumentos são `--settings`, `--mcp-config`, `--strict-mcp-config`, `--plugin-dir` e `--session-id` (UUID novo se `native_session_id` for `None`). `resume_args` devolve `--resume <id>` (conferido no `--help` do 2.1.329). O Claude recusa `--session-id` junto de `--resume` ou `--continue` sem `--fork-session`, então `prepare` omite `--session-id` quando `extra_args` traz `--resume`/`-r` ou `--continue`/`-c` (`claude_conversation`). A chave `token_env` entra no `env` com valor vazio: o launcher coloca o token antes do spawn, porque o spec só traz o nome da variável. `SHELL` vai explícito (valor de `$SHELL` ou `/bin/sh`) para o `portable-pty` não injetar o do pai depois do `env_clear`.

O caminho do binário no comando de cada hook vai entre aspas simples, com `'` interno escapado para o shell (`'"'"'`). O `command` do MCP continua sendo argv, sem aspas.

O plano inclui o hook `PreToolUse` (matcher `Bash|Edit|Write|MultiEdit|NotebookEdit|mcp__.*`) e `permissions.deny` estático com os padrões destrutivos de `[policy]` expressáveis na sintaxe do Claude Code (`Bash(git push *)`, `Bash(git reset --hard *)`, `Bash(sudo *)`, escrita em `~/.claude/**` etc.). `hook_output` em `PreToolUse`: `allow` sai 0; `deny` e `ask` saem 2 com o motivo no stderr (Claude Code bloqueia a tool).

**Leitura de `~/.claude`.** Medido no 2.1.355: deny é avaliado antes dos hooks e vence allow; `Read(!...)` não reabre uma pasta negada; `[!x]` não funciona como negação; `@arquivo` não passa por hook. Por isso não há `Read(~/.claude/**)`. Os itens conhecidos são negados por regras estáticas, que valem também para `cat` e afins no Bash. O resto é negado pelo guarda `octryx hook claude-code ReadGuard <projeto>` (`claude_guard.rs`), um segundo grupo de `PreToolUse` com `onFailure: "block"`, que libera só `projects/<projeto>/memory/` e `projects/<projeto>/<id>/tool-results/`. O projeto da memória é fixado no spawn (o checkout principal, também para worktrees); a pasta da sessão vem do `transcript_path`. O guarda não usa o daemon, resolve `..` e links e nega em caso de dúvida. `CLAUDE_CODE_DISABLE_FILE_MENTIONS=1` faz o Claude ler `@arquivo` com a tool Read. No Bash o guarda só olha o texto do comando.

O detector trata os hooks como fonte primária. `UserPromptSubmit` → `Busy`. `PermissionRequest` → `NeedsAttention`. `Stop` → `Idle`. `SessionEnd` → `Exited`. `SessionStart` com `source` `startup`, `resume` ou `clear` → `Idle`; `compact` e qualquer outro `source` não mudam o estado, para uma compactação no meio do turno não derrubar `Busy`. `Notification` olha `notification_type` e `message`: `permission_prompt` (ou mensagem que fala de permissão) → `NeedsAttention`; `idle_prompt` (`Claude is waiting for your input`, gravado ~60 s depois do `Stop` no 2.1.329) não muda o estado, para um lead parado continuar recebendo injeção; tipo desconhecido também não muda e o payload vai para o log. A tela só cobre o que o hook não viu: `Do you want to proceed?` / `Esc to cancel` → `NeedsAttention`, e o chrome de prompt (`for shortcuts` / `mode on`) → `Idle` no início ou depois de um pedido de permissão. `on_startup_screen` reconhece `Quick safety check` (`FolderTrust`); a opção padrão é "No, exit", então a resposta é Down+Enter para "Yes, I trust this folder". Versão comparada: `2.1.353` (`CLAUDE_TESTED_VERSION`; Fase 0: `2.1.329`). Aceita entrada durante o turno (a instrução de pausa entra no turno em andamento).

`fixtures/claude-code/session.jsonl` é uma sessão real dessa versão, já sanitizada: início, um prompt que volta a `Idle`, um `mkdir` cancelado com Esc (`NeedsAttention` e de volta ao prompt) e `/exit`. `fixtures/claude-code/notification-idle.jsonl` é outra sessão real: um prompt `OK`, o `Stop`, e ~60 s depois o `Notification` de ociosidade, que o replay não transforma em `NeedsAttention`.

## Adapter `codex`

`prepare` não usa `CODEX_HOME`. Os overrides `-c` configuram o servidor MCP `octryx` (`command`, `args`, `env_vars` com os **nomes** de `token_env` e `OCTRYX_DATA_DIR`, `tool_timeout_sec`, `default_tools_approval_mode="approve"` salvo override em `extra_args`), `notify` como argv `["<octryx_bin>", "hook", "codex", "notify"]` e `check_for_update_on_startup=false`. Para `lead` e `worker`, sem hooks de projeto (`.codex/hooks.json` ou `hooks` em `.codex/config.toml`) nem `hooks.*` no perfil, o plano injeta o hook `PreToolUse` (`<octryx_bin> hook --deadline-secs N codex PreToolUse`) e `--dangerously-bypass-hook-trust`; com hooks de projeto, a política não é aplicada e o plano devolve um aviso. `hook_output` em `PreToolUse`: `deny` e `ask` saem 2 com o motivo no stderr. O briefing do papel vai em `developer_instructions`, salvo override. `model_reasoning_effort` é o esforço (`-c`) e `--model`/`-m` o modelo. O valor de `-c` é TOML num único argumento, sem aspas de shell. As skills `/dispatch`, `/ask`, `/status`, `/pause` e `/end` ficam no worktree, com marcador e o diretório no exclude. A antiga skill de teste `octryx-ping` não é mais gerada. A chave `token_env` entra no `env` com valor vazio, como no Claude Code. `SHELL` também vai explícito. `resume_args` devolve o subcomando `resume <id>` (conferido no `--help` do 0.171.0: `codex resume [SESSION_ID]`).

Para `role: worker`, o plano acrescenta `-s workspace-write` (sandbox do Codex) antes dos `extra_args`. Se `managed_worktree`, acrescenta também `-c sandbox_workspace_write.writable_roots` com o git-common-dir (`<repo>/.git`) e o git-dir da worktree (`<repo>/.git/worktrees/<nome>`), formas lógica e canônica. Só o common-dir não basta: o `git add` cria `index.lock` no git-dir.

Para `role: lead`, o sandbox vem de `codex_lead_sandbox` (`-s workspace-write` com as mesmas raízes Git graváveis, porque o lead commita e faz merge, ou `-s read-only`; `none` não acrescenta `-s`). Se `extra_args` já define o sandbox (`-s`, `--sandbox`, `--full-auto`, `--yolo`, `sandbox_mode`), o Octryx não acrescenta o seu e registra um aviso. `codex_lead_uses_octryx_sandbox` decide se o lead roda sob o sandbox de SO do Octryx (`danger-full-access` explícito ou `none`) ou mantém o nativo do Codex (`--full-auto`, `workspace-write`, `read-only`).

Sob o sandbox de SO, `adapt_plan_for_os_sandbox` troca `-s workspace-write` por `-s danger-full-access` (o seatbelt do Codex falha aninhado no perfil do Octryx), remove os `sandbox_workspace_write.*` e acrescenta `--ask-for-approval never` quando o usuário não definiu a aprovação.

O detector lê `OSC 7501`: `working` → `Busy`, `blocked` com `kind=permission` → `NeedsAttention`, `idle` e `done` → `Idle`, `clear` não muda o estado (vem antes do `Exited`). `notify` com `type` `agent-turn-complete` confirma `Idle` só para o primeiro `thread-id` observado; outro thread é ignorado. A tela só cobre o diálogo `Would you like to run the following command?` / `Press enter to confirm or esc to cancel`. `on_startup_screen` reconhece `Update available` (Esc, o rodapé diz "esc skip") e `Trust this folder?` (Enter na opção já selecionada). `prepare` passa `-c check_for_update_on_startup=false` para prevenir o primeiro modal. O detector também emite sinais de tela (`on_screen_signals`) para `• Blocked by hook` e `• Hook failed`, um por turno. Versão comparada: `0.179.0` (`CODEX_TESTED_VERSION`; Fase 0: `0.169.0`). Aceita entrada durante o turno.

`fixtures/codex/session.jsonl` é uma sessão real dessa versão, já sanitizada: prompt ocioso, turno que responde `42` (`done` e o `notify` do thread principal), o `notify` de título de outro thread (o replay não muda o estado), `mkdir` em `/tmp` cancelado com Esc (`blocked` `kind=permission`, depois `working` e `idle`) e `state=clear` antes do exit.

## Adapter `antigravity`

`prepare` define os arquivos do worktree `.agents/hooks.json` (`SessionStart`, `PreInvocation`, `Stop`, comando entre aspas simples), `.agents/plugins/octryx/plugin.json`, `.agents/plugins/octryx/mcp_config.json` (timeout em milissegundos, `command` como argv) e as skills `/dispatch`, `/ask`, `/status`, `/pause` e `/end` em `.agents/plugins/octryx/skills/<slug>/SKILL.md`. Tudo leva marcador e entra no exclude. Se `.agents/hooks.json` já existe sem o marcador, o plano não o substitui, registra um aviso, e o detector usa a tela também para `Busy` (qualquer texto que não seja o prompt) e `Idle` (`for shortcuts`). Com os hooks instalados, `SessionStart` → `Idle`, `PreInvocation` → `Busy` e `Stop` → `Idle`. A tela pede `NeedsAttention` em `Requesting permission for:` / `Run this command?` e, depois desse estado, `for shortcuts` volta a `Idle` (cancelar com Esc não depende de um `Stop`). `Exited` vem do processo. O payload é camelCase (`conversationId`). `resume_args` devolve `--conversation <id>` (conferido no `--help` do 1.5.13). Versão comparada: `1.6.1` (`AGY_TESTED_VERSION`; Fase 0: `1.5.13`). Os `permissions.deny` do `--settings` usam a forma `command(git push)` (prefixo do comando); regras `Bash(...)` são ignoradas pelo agy (medido no 1.6.1). Aceita entrada durante o turno; o `Stop` também chega entre comandos de um mesmo pedido. `SHELL` vai explícito no `env`, como nos outros adapters.

O plano inclui `PreToolUse` em `.agents/hooks.json`. `hook_output` em `PreToolUse` imprime `{"decision":"allow"|"deny"|"ask","reason":...}` no stdout e sai 0. `--settings` leva `permissions.deny` (aceito pelo CLI 1.5.13, não é "unknown setting"), `permissions.allow` com `mcp(octryx*)` / `mcp(octryx_octryx/*)` e cada tool do catálogo (sem diálogo de confirmação), e, se `managed_worktree`, `trustedWorkspaces` com as formas lógica e resolvida do `workdir`. `--settings` é só da sessão e **não grava** em `~/.gemini/antigravity-cli/settings.json`. Conferido em 1.5.13, sanitizado:

```
agy -p "OK" --output-format json --mode plan --settings '{"noSuchKey":true}'
Error: --settings: unknown setting "noSuchKey"   # exit 1

agy -p "OK" --output-format json --mode plan --settings '{"trustedWorkspaces":["/tmp/octryx-b1-trust"]}'
# exit 0; a chave foi aceita (não é unknown setting).
# sha256 e mtime de settings.json iguais aos de antes; o caminho do probe não entrou na lista.
```

`--settings` no `--help` do CLI: "Settings for this session only, never saved". O `-p` não exercita o diálogo do TUI de pasta confiável; a chave é a mesma que o TUI grava na config global quando o operador aceita persistir.

## Adapter `kiro`

Programa `kiro-cli`, argumentos `chat --agent-engine v3 --trust-workspace --agent octryx-<papel>` seguidos de `extra_args`. `prepare` planeja a criação de `.kiro/agents/octryx-<lead|worker|reviewer>.json` no worktree, com marcador `_octryx` e exclude do arquivo e de `.json.bak` (o Kiro pode deixar o backup; `cleanup` remove só o backup com o marcador da sessão). O nome é fixo por papel porque, na retomada, o Kiro usa o agente gravado na conversa e ignora `--agent`. Um agente com marcador de outra sessão do Octryx é substituído; arquivo sem marcador é do usuário e fica intacto, com aviso.

O agente usa o formato nativo da V3: `tools: ["*"]`, `permissions.rules` com `capability: all` / `effect: allow`, `includeMcpJson: false`, o servidor MCP `octryx` (`<octryx_bin> mcp`), o briefing do papel em `prompt` e cinco hooks (`agentSpawn`, `userPromptSubmit`, `preToolUse`, `stop`, `postToolUse`). O último envia apenas um objeto vazio para marcar o fim. A proteção vem do hook `preToolUse` (`hook --deadline-secs N kiro preToolUse`) e do sandbox de SO. `hook_output`: `deny` e `ask` saem 2 com o motivo no stderr.

O detector usa `userPromptSubmit` → `Busy` e `stop` → `Idle`; `agentSpawn` não muda o estado (chega no primeiro turno, depois do prompt). A tela cobre o menu de permissão (`Allow once` seguido de `Deny`/`Reject` perto do rodapé, sem o prompt `› ask a question or describe a task`) → `NeedsAttention`; um log `tool_call_approval` sozinho não conta. Durante o turno, o detector ignora silêncio e prompts antigos. OSC 7501 bloqueado tem prioridade sobre redesenhos da tela. Fora do turno vale o detector de prompt com silêncio de 2 s. Não aceita entrada durante o turno. `resume_args` devolve `--resume-id <id>`; `native_resume_lease` aponta para `~/.kiro/session-leases/<id>.lease`, porque o Kiro segura a conversa por até um minuto depois do fechamento do terminal. Estado e credenciais ficam em `~/.kiro` e `Library/Application Support/kiro-cli`. Versão comparada em `KIRO_TESTED_VERSION` é a `3.14.0`. O teste opcional `cargo test -p octryx-adapters validate_native_kiro_agent -- --ignored` precisa do CLI autenticado. Valida o agente com hooks e MCP e confere as opções de retomada na ajuda, sem iniciar conversa.

Cada worker Kiro recebe um `TMPDIR` próprio. O prompt orienta consultar `printenv TMPDIR`, usar o caminho absoluto e avisar o lead se a correção falhar. A sessão libera os artefatos ao terminar.

## Formato de fixture (F5)

Um evento por linha, JSON. Linhas vazias e comentários `#` são ignorados. A ordem das linhas é a ordem do replay; `t_ms` guarda o instante original e não dispara silêncio sozinho.

```json
{"t_ms":0,"kind":"output|osc|hook|screen|silence|exit","data":{}}
```

| `kind` | `data` |
| --- | --- |
| `output` | string UTF-8 |
| `osc` | `{"code":7501,"data":"state=working:app=codex"}` |
| `hook` | `{"harness":"claude-code","name":"Stop","stdin":"<json>"}` ou `{"harness","name","payload":{...}}` |
| `screen` | `{"text":"linha1\nlinha2","cursor":[linha,coluna],"cols":80}` ou uma string com o texto |
| `silence` | `{"ms":1000}` ou um número |
| `exit` | `{"code":0}`, um número, ou `null` |

Fixtures de sessões reais ficam em `fixtures/<harness>/`. O sintético `fixtures/pty-generic/idle-busy-idle.jsonl` cobre `Idle → Busy → Idle` com prompt `(?m)\$$` e silêncio de 1000 ms. Telas de modal de inicialização (D27), capturadas com `pty-probe` e sanitizadas, ficam em `fixtures/startup/`.

## Como preparar uma fixture

Crie uma sequência sintética no formato JSONL acima com as transições relevantes. Use identificadores fictícios e caminhos temporários. Não registre sessões reais, credenciais ou logs brutos. Revise o conteúdo e execute `scripts/check-sensitive.sh` após adicionar o arquivo ao índice.

## Testes

`cargo test -p octryx-adapters` não usa rede nem harness instalado. Testes com harness real ficam `#[ignore]` e o resultado (sem dados de conta) entra neste README.

## Revisor oneshot

`Adapter::oneshot_plan` / `parse_oneshot_output` nos quatro harnesses (Claude Code, Codex, agy e Kiro). O Kiro roda `chat --no-interactive --agent-engine v3 --workspace-trust trusted --agent octryx-reviewer` com um agente só leitura (`read`, `grep`, `glob`; `fs_read`), recebe o schema no texto do prompt e usa o parser do agy. O schema do `Verdict` vai para `session_dir/verdict.schema.json` (sem marcador). Conferido no `--help` instalado:

| Harness | Plano | Parser |
| --- | --- | --- |
| Claude Code 2.1.329 | `-p --output-format json --permission-mode plan --tools Read,Grep,Glob --json-schema <JSON inline>` (`--help`: o schema **não** é caminho de arquivo) | envelope `structured_output` ou `result` |
| Codex 0.171.0 | `exec --json --ephemeral -s read-only --output-schema <arquivo> --skip-git-repo-check --ignore-user-config`; o schema é fechado (`required` com todas as `properties`, exigência do `response_format`) | NDJSON `item.completed` / `agent_message.text` |
| agy 1.5.13 | `-p <prompt> --output-format json --mode plan --json-schema <arquivo>` | envelope `structured_output` ou `response` |

`pty-generic` continua `Unsupported`.

Fixtures sanitizadas: `fixtures/claude-code/oneshot-verdict.json`, `fixtures/codex/oneshot-verdict.jsonl`, `fixtures/antigravity/oneshot-verdict.json`.

```bash
cargo test -p octryx-adapters --test oneshot real_ -- --ignored --nocapture
```

Executado em 2026-11-20, permissões normais, configs globais com o mesmo SHA-256 antes e depois:

| Teste | Harness | Resultado |
| --- | --- | --- |
| `real_claude_oneshot_returns_verdict` | Claude Code 2.1.329 | `Verdict { approved }` em 8,3 s |
| `real_codex_oneshot_returns_verdict` | Codex 0.171.0 | `Verdict { approved }` em 4,0 s |
| `real_agy_oneshot_returns_verdict` | agy 1.5.13 | `Verdict { approved }` em 23,0 s |
| `real_agy_calls_octryx_mcp_tool_without_confirmation` | agy 1.5.13 | tool `status` do servidor `octryx` chamada sem diálogo (stamp gravado), 16,7 s |

### Teste manual com harness real

Captura com `pty-probe` (sem alterar o spike) em workdirs sob `/tmp`. Respostas aplicadas ao modal; pasta confiável de teste revertida depois.

| Harness | Modal | Resposta | Resultado |
| --- | --- | --- | --- |
| Claude Code 2.1.329 | `Quick safety check` (padrão: "No, exit") | Down+Enter | UI principal (`Claude Code v2.1.329`, `auto mode on`) |
| Codex 0.169.0 | `Update available` (rodapé: "esc skip") | Esc | Depois de um segundo Esc, `Trust this folder?`. Enter na opção 1 **não** deve ser usado: confirma "Update now" |
| Codex 0.169.0 | `Trust this folder?` (padrão: "Trust and continue") | Enter | (daemon só aplica com `managed_worktree`) |
| agy 1.5.13 | `Do you trust the contents of this project?` (padrão: Yes) | Enter | UI principal com anúncio `Introducing … esc to dismiss` |
| agy 1.5.13 | `esc to dismiss` | Esc | Anúncio some; pode aparecer outro (`Auto is now the default…`) |

`check_for_update_on_startup=false` no plano do Codex evita o modal de update. `trustedWorkspaces` com os dois caminhos, só se `managed_worktree`, evita o de confiança no agy.

Teste real da política (TASK-B2): repositório git temporário **sem remoto**; stub `octryx` que em `PreToolUse` escreve `blocked by octryx test policy: git push` no stderr e sai 2. `claude -p --tools Bash --settings <sessão>` com o prompt mínimo pedindo `git push` devolveu `result: BLOCKED` e `permission_denials` com `tool_name: Bash` e `command: git push`. O `git push` não chegou a executar (não houve erro de remote). Config global inalterada.

```bash
scripts/check.sh
```

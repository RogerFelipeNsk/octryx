# EXEC-014 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §19, D16, D26, D30, D31, D32, D34, D35; [relatório da EXEC-013](../../../reports/exec-013-sandbox.md).

**Checks padrão:** `scripts/check.sh`. Depois do `git add`, `scripts/check-sensitive.sh` (o lead roda).

## Contexto

- **Pontos de extensão.** Um adapter implementa `Adapter` (`crates/octryx-adapters/src/adapter.rs`): `prepare`, `detector`, `hook_output`, `trust_entries`, `oneshot_plan`/`parse_oneshot_output`, `resume_args`, `sandbox_state_dirs`, `adapt_plan_for_os_sandbox`, `version_args`/`check_version`. O modelo mais próximo do Kiro é o **Claude Code** (`claude.rs`): hooks com o mesmo formato de JSON e bloqueio por código de saída. Registros onde o adapter precisa entrar: `adapter_for_harness` (`octryx-adapters/src/lib.rs`), `normalize_harness` e a chave do id nativo (`hook.rs`), `build_adapter` (`octryxd/src/sessions.rs`), `octryx init` (perfis) e `octryx doctor` (`octryx-cli`). O lead sobe por `octryx <perfil>` (`Launch`).
- **Medição do lead, Kiro CLI 3.8.2 (2026-12-18).**
  - **Agente da sessão:** `.kiro/agents/<nome>.json` no workdir, carregado com `chat --agent <nome>`. Validado com `kiro-cli agent validate --path`. O Kiro **reescreve o arquivo no formato universal** ao lançar a V3 (e deixa um `.bak`), então o adapter já grava nesse formato:
    ```json
    {"name": "octryx-<sessão>", "description": "...", "tools": ["*"], "allowedTools": ["..."],
     "mcpServers": {"octryx": {"command": "<bin>", "args": ["mcp"]}},
     "hooks": [{"name": "pre-0", "trigger": "preToolUse", "matcher": "*",
                "action": {"type": "command", "command": "<cmd>"}, "timeout": 10}]}
    ```
    Gatilhos medidos: `agentSpawn`, `userPromptSubmit`, `preToolUse`, `postToolUse`, `stop`. No modo interativo dispararam `agentSpawn`, `userPromptSubmit` (início do turno) e `stop` (fim do turno).
  - **Payload do `preToolUse`** (stdin), igual ao do Claude: `{"session_id": "sess_<uuid>", "hook_event_name": "PreToolUse", "cwd": "...", "tool_use_id": "...", "tool_name": "execute_bash", "tool_input": {"command": "echo hi > note.txt", "description": "...", "cwd": null, ...}}`.
  - **Bloqueio:** hook de `preToolUse` que sai com **2** e escreve o motivo no stderr bloqueia a ferramenta; o Kiro mostra o motivo e não tenta de novo. Saída 0 libera.
  - **Lançamento:** `kiro-cli chat --agent-engine v3 --trust-workspace --agent <nome>`. Sem `--agent-engine v3`, aparece um modal de migração "Kiro CLI 3.0 is here" cuja escolha grava preferência global: **nunca** responder. `--trust-workspace` vale só para o lançamento e não grava nada (conferido em `~/.kiro/settings`, `~/.kiro/workspace-roots` e `~/Library/Application Support/kiro-cli`). Colagem com bracketed paste funciona.
  - **Telas da V3:** ocioso com a linha `›  ask a question or describe a task ↵` e a barra `<agente> · auto · ◔ N%   <cwd> · (<branch>)`; fim de turno com `turn N credits · session N credits · Ns`. Avisos de servidores MCP **globais** do usuário (por exemplo `• metabase requires OAuth   Ctrl+y: Authenticate`) aparecem na tela e não são modal.
  - **MCP:** o servidor `octryx` do agente da sessão sobe. Sem token de sessão, `octryx mcp` lista zero tools (o modelo diz que não há tools do octryx); com o daemon, o token vem do ambiente da sessão.
  - **Modo de um turno:** `kiro-cli chat --no-interactive --agent-engine v3 --agent <nome> [--trust-tools=<lista>] "<prompt>"`. Saída em texto (`[tool] ...`, a resposta no fim) ou `--output-format stream-json` (eventos ACP em JSON Lines). `--workspace-trust trusted|untrusted` para o modo não interativo. `--require-mcp-startup` falha se **qualquer** servidor (inclusive os globais do usuário) não subir: não usar.
  - **Retomada:** `--resume-id <SESSION_ID>`; o id é o `session_id` dos hooks.
  - **Onde grava:** `~/.kiro/` (`sessions/`, `session-index/`, `logs/`, `cache/`, `secrets.json`, `identities/`, `enterprise-management/`) e `~/Library/Application Support/kiro-cli/`. Arquivos de comportamento em `~/.kiro/settings/` (`cli.json`, `mcp.json`, `permissions.yaml`), `~/.kiro/agents/`, `~/.kiro/hooks/`, `~/.kiro/steering/`, `~/.kiro/powers/`.
  - **Sandbox próprio:** o Kiro imprime `[sandbox] Sandbox is off` por padrão. Rodou dentro do `sandbox-exec` do Octryx sem problema (sessão `macos-seatbelt`).
- **Codex 0.179.** O Codex tem hooks no estilo do Claude (`PreToolUse` etc.), mas hooks de projeto (`.codex/hooks.json`) só rodam com um `trusted_hash` por hook gravado em `[hooks.state]` da config **global**; `-c projects."<dir>".trust_level` não basta, e o hash não é reproduzível de forma documentada. Na EXEC-013, um worker Codex no sandbox de SO chegou a pedir aprovação de um comando: sem lead olhando, o worker fica parado.
- **`agy` 1.6.1 (achados da EXEC-013, medidos de novo pelo lead na L0).** (a) `tool status is not enabled for server octryx`: **não** é falta de token — o processo `octryx mcp` do plugin recebe `OCTRYX_SESSION_TOKEN` e `OCTRYX_DATA_DIR` e lista as tools. O agy registra o servidor de plugin como `<plugin>_<servidor>`, ou seja **`octryx_octryx`** (as tools aparecem em `~/.gemini/antigravity-cli/mcp/octryx_octryx/`), e as regras de permissão do adapter já usam esse nome. O modelo, sem saber disso, chama `call_mcp_tool` com `ServerName: "octryx"` e recebe o erro. Com o prompt dizendo `ServerName octryx_octryx`, `status` respondeu com a lista de sessões (sessão `macos-seatbelt`). (b) `enableTerminalSandbox: false` no `--settings` é ignorado; o lead mede de novo na L2.
- **Kiro, medição complementar do lead.** `allowedTools: ["*"]` vira `permissions: {rules: [{capability: "all", effect: "allow"}]}` no arquivo reescrito, e o `execute_bash` roda sem diálogo. O marcador `_octryx` é **preservado** na reescrita. O `.bak` aparece mesmo quando o arquivo já está no formato universal. Nomes de tools do Octryx soltos em `allowedTools` (`status`, `send`) não valem no Kiro; para MCP a forma é `@octryx` ou `@octryx/<tool>`.
- **Kiro, formato nativo da V3 (medido na K3).** Com o worktree só leitura (revisor no sandbox), um agente no formato legado (`allowedTools`) faz o Kiro sair com `agent "<nome>" needs upgrading for this agent engine, stopping (exit 4)`. Com `permissions.rules` e os nomes de tools da V3 (`read`, `grep`, `glob`), sem `allowedTools` e sem `kiroUpgrade`, o Kiro carrega o arquivo sem reescrever e sem `.bak`, tanto no revisor (`fs_read`) quanto no worker (`all`, hooks e MCP). Os dois agentes do adapter usam esse formato.
## Decisões desta execução

| # | Decisão |
| --- | --- |
| K1 | **`KiroAdapter`** (`crates/octryx-adapters/src/kiro.rs`), id `kiro`, programa `kiro-cli`. `prepare` grava `.kiro/agents/octryx-<sessão>.json` (formato universal acima; `git_exclude` do arquivo e do `.bak`) e monta `chat --agent-engine v3 --trust-workspace --agent octryx-<sessão>`. Se já existir `.kiro/agents/octryx-<sessão>.json` sem o marcador da sessão, não sobrescreve (mesma regra do `agy`). `cleanup` remove o arquivo e o `.bak`. |
| K2 | **Hooks do agente da sessão** chamam `octryx hook kiro <Evento>`: `agentSpawn`, `userPromptSubmit`, `preToolUse` (matcher `*`), `stop`. Timeout do `preToolUse` igual ao do Claude para comportar a fila de aprovação. `hook_output` do Kiro: decisão `deny` → saída 2 com o motivo no stderr; `allow`/sem decisão → 0. `ask` espera a fila como no Claude. O `[policy]` casa `execute_bash` pelo `tool_input.command`; ferramentas de escrita de arquivo seguem as regras de caminho que o Claude já usa, mapeando os nomes do Kiro (`fs_write` e afins, a confirmar no código pelo payload). |
| K3 | **Detector** do Kiro: hooks como fonte principal (D16): `agentSpawn` → Idle, `userPromptSubmit` → Busy, `stop` → Idle, `preToolUse` com `ask` pendente → NeedsAttention. Tela só como fallback: ociosa com `›  ask a question or describe a task`. Id nativo = `session_id` do payload; `resume_args` = `["--resume-id", id]`. `accepts_input_while_busy` = false até medição real. |
| K4 | **`allowedTools`** do agente: worker e lead liberam as ferramentas internas e `@octryx` (o guardrail é o `preToolUse` + sandbox de SO), sem `--trust-all-tools`. Revisor oneshot: `--no-interactive`, agente próprio só leitura (sem escrita nem shell), `--workspace-trust trusted`, prompt com o schema do veredito; `parse_oneshot_output` extrai o primeiro objeto JSON do texto (como o `agy`). |
| K5 | **Sandbox de SO:** `sandbox_state_dirs` = `~/.kiro` e `~/Library/Application Support/kiro-cli`. O gerador (`sandbox.rs`) ganha a negação de escrita dos arquivos de comportamento do Kiro: `~/.kiro/settings`, `~/.kiro/agents`, `~/.kiro/hooks`, `~/.kiro/steering`, `~/.kiro/powers`. Sem `adapt_plan_for_os_sandbox` (o sandbox do Kiro vem desligado). |
| K6 | **Confiança:** `trust_entries` vazio (o `--trust-workspace` não grava nada). **`octryx init`** ganha o perfil `kiro` (adapter `kiro`, `env_allow` como o do Claude); **`doctor`** conhece o `kiro-cli` e a versão testada `KIRO_TESTED_VERSION = "3.8.2"`. README: Kiro na tabela de guardrails por harness e papel. |
| M1 | **`agy`:** (a) toda instrução que o Octryx entrega ao agy e cita tools MCP diz o nome real do servidor: as skills do plugin (`skill_markdown` para o agy, ou um parâmetro por adapter) ganham a linha "No agy, as tools do Octryx estão no servidor MCP `octryx_octryx` (por exemplo `call_mcp_tool` com `ServerName: \"octryx_octryx\"`, `ToolName: \"status\"`)". Mesma nota no texto que o daemon digita no worker agy quando há task, se houver menção às tools. Sem mudar o nome do plugin nem do servidor (as regras de permissão já dependem dele). (b) Fica para a L2 do lead; se a falha do `chmod ~/.gemini/sandbox/profiles` se repetir, o lead decide entre `~/.gemini/sandbox` em `sandbox_state_dirs` e só documentar. |
| M2 | **Codex:** worker no sandbox de SO sobe com `-a never` (o perfil de fora é o limite; sem isso o worker pode parar pedindo aprovação sem ninguém olhando). Flag de aprovação explícita do usuário em `extra_args` não é sobrescrita. Versões testadas: `CODEX_TESTED_VERSION = "0.179.0"`, `CLAUDE_TESTED_VERSION = "2.1.352"`, `AGY_TESTED_VERSION = "1.6.1"`. D31 e README registram por que o `[policy]` continua fora do Codex (aprovação de hook gravada só na config global). |

## Tarefas do worker

### TASK-K1 — Adapter do Kiro: plano de spawn e agente da sessão
K1, K4 (parte do worker/lead), K6 (registros, `init`, `doctor`, versão). Testes: plano com o agente no formato universal, hooks e MCP; `git_exclude`; não sobrescreve arquivo alheio; `cleanup`; `octryx init` com o perfil `kiro`; `doctor` reconhece a versão.

### TASK-K2 — Hooks, política e detector
K2, K3, K5. Testes com `kiro-cli` falso (script) pelo daemon: `userPromptSubmit`/`stop` mudam o estado; `preToolUse` com regra `deny` sai 2 e o comando não roda; `ask` entra na fila e é liberado pela aprovação; id nativo gravado e `resume_args`; perfil Seatbelt com as negações do Kiro; worker Kiro falso no `sandbox-exec` real commita e usa o MCP.

### TASK-K3 — Revisor oneshot e lead
K4 (revisor), retomada na `run.resume`, lead pelo `octryx kiro`. Testes: `oneshot_plan` só leitura e parse do veredito; `run.resume` usa `--resume-id`; ciclo com revisor Kiro falso até `APPROVED`.

### TASK-M1 — Melhorias do Codex e do agy
M2 e a parte de código de M1 que o lead especificar. Testes: worker Codex no sandbox de SO com `-a never` (e respeitando flag do usuário); MCP do agy com as variáveis de sessão; versões testadas.

## Tarefas do lead

- **L0 — Medição do agy (antes da M1).** Ambiente do processo MCP do plugin; forma de desligar o sandbox de terminal.
- **L1 — Kiro real.** Worker no sandbox (commit, MCP `status`, escape negado, `deny` do `[policy]`), lead num ciclo curto até `APPROVED` com revisor Kiro, pausa e retomada. Conferir que `~/.kiro/` não ganhou agente, hook, confiança nem configuração.
- **L2 — Codex e agy reais.** `scripts/real/sandbox-workers.sh codex agy` sem aprovações e com MCP do agy; `cycle` com worker Codex.
- **L3 — Fechamento.** Relatório `docs/reports/exec-014-kiro.md`, roadmap, README; suíte inteira fora do sandbox; merge na `main` local, sem push.

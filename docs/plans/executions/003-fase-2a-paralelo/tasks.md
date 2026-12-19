# EXEC-003 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências obrigatórias: [`docs/architecture.md`](../../../architecture.md) §9 (sessões, adapters por harness, requisitos do PTY), [matriz de capacidades](../../../research/harness-capability-matrix.md) e os relatórios por harness em [`docs/research/`](../../../research/). O código dos spikes em `spikes/pty-lab/` pode ser consultado e reaproveitado (copiando e adaptando para o crate), mas **não deve ser alterado**.

**Contrato compartilhado** (já existe, não altere): `octryx_core::{SessionId, SessionRole, SessionState, StateChange, StateSource, OscSequence, ScreenView}` em `crates/octryx-core/src/session.rs`.

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| F1 | Sem `unsafe` (lint do workspace). Sinais, grupos de processo e termios via `nix` (já declarado). |
| F2 | `octryx-pty` não depende de `octryx-bus` nem de `octryx-adapters`; `octryx-adapters` não depende de `octryx-pty` nem de `octryx-bus`. A ligação entre eles é a EXEC-004. |
| F3 | Ambiente **explícito**: o processo filho recebe só as variáveis passadas (equivalente a `env_clear` + lista). |
| F4 | Testes automáticos usam processos falsos (`sh`, `python3`, scripts de fixture). Testes com harness real ficam `#[ignore]` e são descritos no README do crate. |
| F5 | Fixtures de sessões reais: formato JSONL descrito na TASK-B1, sanitizados e versionados em `crates/octryx-adapters/fixtures/`. |
| F6 | Arquivos que um adapter cria **no worktree** levam um marcador do Octryx (comentário ou campo `"_octryx": "<session-id>"`), entram em `.git/info/exclude` e nunca sobrescrevem um arquivo existente sem o marcador (D17). |

---

## Trilha A — `octryx-pty` (worker `agy-a`)

Caminhos permitidos em toda a trilha: `crates/octryx-pty/**`.

### TASK-A1 — `PtySession` básico

**Objetivo.** Rodar um processo num PTY com controle total de ambiente, entrada, tamanho e encerramento.

**Especificação**

- `PtySession::spawn(SpawnSpec)`, com `SpawnSpec { program, args, cwd (obrigatório), env: Vec<(String, String)>, cols, rows, raw_log: Option<PathBuf>, ring_capacity: usize }`.
- O filho roda em sessão e grupo próprios.
- `pid()`, `write(&[u8])`, `paste(text, submit: bool)` (*bracketed paste* `ESC[200~ … ESC[201~` e, se `submit`, `\r`), `resize(cols, rows)`, `wait() -> Option<i32>`, `terminate(grace: Duration)` (`SIGTERM` no grupo e, após o prazo, `SIGKILL`).
- Leitura em thread própria: os bytes vão para um ring buffer (os últimos `ring_capacity` bytes) e, se configurado, para o log bruto.
- `Drop` encerra o grupo.

**Critérios de aceite**

1. Variável que não foi passada **não aparece** no filho (testar com `env`), e `cwd` é respeitado (testar com `pwd`).
2. `paste("roger", true)` responde a um `read` de shell.
3. `resize` aparece no filho (`stty size`).
4. `terminate` mata também netos (`sh -c 'sleep 100 & sleep 100 & wait'`), verificado sem órfãos.
5. Ring buffer mantém só os últimos N bytes; o log bruto é idêntico aos bytes lidos.
6. `Drop` sem `terminate` também não deixa órfãos.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A2 — Emulador, OSC e `CSI 6 n`

**Objetivo.** Manter o estado da tela, extrair sinais OSC e responder ao pedido de posição do cursor.

**Especificação**

- Emulador `vt100` alimentado pela saída. `screen()` devolve um snapshot que implementa `octryx_core::ScreenView`. `redraw_bytes()` devolve os bytes para redesenhar a tela atual num terminal limpo.
- Extrator de OSC sobre o fluxo bruto: reconhece `ESC ] <code> ; <data>` terminado por `BEL` ou `ST` (`ESC \`), inclusive **quebrado entre leituras**, e emite `OscSequence` para um canal ou callback.
- `CSI 6 n` (`ESC [ 6 n`): quando a sessão **não tem cliente conectado**, responde `ESC [ <linha> ; <coluna> R` (base 1) com o cursor do emulador. Com cliente conectado, não responde (o cliente responde).

**Critérios de aceite**

1. `ScreenView::text()` mostra o que o processo imprimiu, inclusive depois de limpar a tela e mover o cursor.
2. Testes do extrator: `BEL`, `ST`, sequência quebrada em 2 e em 3 leituras, várias sequências na mesma leitura, e as sequências reais do Codex da Fase 0 (`7501;state=working:app=codex`, `7501;state=blocked:app=codex:kind=permission`, `7501;state=clear`).
3. Teste de `CSI 6 n`: um processo que pede a posição e espera a resposta recebe-a sem cliente conectado e não a recebe da sessão quando há cliente (simulado).
4. `redraw_bytes()` aplicado num segundo emulador vazio reproduz o mesmo texto de tela.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A3 — Assinantes e `SessionManager`

**Objetivo.** Permitir vários clientes assistindo à mesma sessão e gerenciar várias sessões.

**Especificação**

- `attach(client_size)` devolve um handle com os bytes de redesenho iniciais e o fluxo ao vivo da saída. Vários clientes ao mesmo tempo; `detach` explícito ou ao soltar o handle. Política de tamanho: vale o cliente com foco mais recente (`focus()`), que redimensiona o PTY.
- `SessionManager`: registro `SessionId → sessão`; `spawn`, `get`, `list`, `kill`, `kill_all`. Trait `SessionObserver` com `on_spawn`, `on_output`, `on_osc`, `on_exit` (sem dependência do bus; a EXEC-004 liga isso ao bus e aos adapters).
- `SessionManager` encerra todas as sessões ao ser solto.

**Critérios de aceite**

1. Dois clientes recebem os mesmos bytes; um cliente que conecta depois recebe o redesenho da tela atual.
2. `focus()` de outro cliente redimensiona o PTY para o tamanho dele.
3. O observer recebe `on_osc` e `on_exit` com os dados corretos.
4. `kill_all` e o `Drop` do manager não deixam órfãos com várias sessões abertas.
5. **Teste com harness real** (`#[ignore]`, documentado em `crates/octryx-pty/README.md`): sobe `claude`, `codex` ou `agy` numa `PtySession` com ambiente explícito mínimo (o necessário para o harness autenticar, sem herdar o ambiente inteiro), espera o prompt pela tela, confirma o texto pelo `ScreenView` e encerra sem órfãos. O README registra o resultado **sem dados de conta**. Prova o X1.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

---

## Trilha B — `octryx-adapters` (worker `grok-b`)

Caminhos permitidos em toda a trilha: `crates/octryx-adapters/**`.

### TASK-B1 — Núcleo dos adapters e adapter genérico

**Especificação**

- `SessionSpec { session_id, role, workdir, session_dir, octryx_bin, token_env: String, native_session_id: Option<String>, mcp_timeout_secs: u32 (padrão 300), extra_args: Vec<String> }`. `session_dir` é um diretório do Octryx, fora do repositório, para arquivos que não precisam ficar no worktree.
- `SpawnPlan { program, args, env: BTreeMap<String, String>, files: Vec<PlannedFile>, git_exclude: Vec<String>, warnings: Vec<String> }`, com `PlannedFile { location: SessionDir | Workdir, path, contents, marker: bool }`. Dados puros, sem I/O.
- `materialize(&SpawnPlan, &SessionSpec)` escreve os arquivos e acrescenta `git_exclude` em `.git/info/exclude` do worktree; recusa sobrescrever arquivo sem marcador (F6). `cleanup(&SpawnPlan, &SessionSpec)` remove **só** arquivos com o marcador e as linhas que acrescentou no exclude.
- Trait `Adapter`: `id()`, `prepare(&SessionSpec) -> Result<SpawnPlan>`, `detector(&SessionSpec) -> Box<dyn StateDetector>`, `version_args()` e `check_version(output) -> VersionCheck` (aviso quando a versão difere da testada na Fase 0).
- Trait `StateDetector`: `on_output(&[u8])`, `on_osc(&OscSequence)`, `on_screen(&dyn ScreenView)`, `on_hook(&HookEvent)`, `on_silence(Duration)`, `on_exit(Option<i32>)`, cada um devolvendo `Option<StateChange>`. Não emite a mesma mudança duas vezes seguidas.
- `HookEvent { harness, name, native_session_id: Option<String>, payload: serde_json::Value }` e `parse_hook(harness, name, stdin) -> Result<HookEvent>`, normalizando os formatos de cada harness. É o que o futuro comando `octryx hook <harness> <evento>` vai chamar.
- Adapter `pty-generic`: regex de prompt e de permissão configuráveis e silêncio → `Idle`.
- **Fixtures (F5):** um evento por linha, `{ "t_ms": 0, "kind": "output|osc|hook|screen|silence|exit", "data": ... }`. `replay(detector, fixture) -> Vec<StateChange>` para os testes. Documentar o formato e **como gravar um fixture** (por exemplo, com o `pty-probe` de `spikes/pty-lab` e o `hook_recorder.py` de `spikes/harness-probes/common`, rodando de fora, sem alterá-los) em `crates/octryx-adapters/README.md`.

**Critérios de aceite**

1. `materialize` recusa sobrescrever arquivo do usuário; `cleanup` remove só o que é do Octryx; o exclude volta ao estado original (testes em repositório git temporário).
2. `pty-generic` passa por `Idle → Busy → Idle` num fixture sintético.
3. `replay` e o formato de fixture testados.
4. Detector não repete a mesma mudança.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-B2 — Adapter Claude Code

Base: [relatório do Claude Code](../../../research/harness-claude-code.md).

**Especificação**

- `prepare`: arquivo de settings em `session_dir` com hooks `SessionStart`, `UserPromptSubmit`, `PermissionRequest`, `Notification`, `Stop` e `SessionEnd` chamando `<octryx_bin> hook claude-code <Evento>`; config MCP em `session_dir` com o servidor `octryx` (`<octryx_bin> mcp`) e timeout; diretório de plugin em `session_dir` com um comando de teste; argumentos `--settings`, `--mcp-config`, `--strict-mcp-config`, `--plugin-dir`, `--session-id <uuid>` (gerado se `native_session_id` for `None`); o token da sessão vai no `env`.
- Detector: `UserPromptSubmit` → `Busy`, `PermissionRequest` → `NeedsAttention`, `Stop` → `Idle`, `SessionEnd` → `Exited`; leitura de tela como fallback (padrões do relatório).

**Critérios de aceite**

1. Testes do `SpawnPlan`: argumentos, JSON gerado válido e com os hooks e o MCP esperados, nada escrito no worktree.
2. **Fixture gravado de uma sessão real** (sanitizado): início → `Idle`; prompt → `Busy` → `Idle`; pedido de permissão → `NeedsAttention` → cancelado → `Idle`; saída → `Exited`. O replay produz essa sequência. Prova parte do X2.
3. Testes de `parse_hook` com payloads reais (sanitizados).

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B3 — Adapter Codex

Base: [relatório do Codex](../../../research/harness-codex.md).

**Especificação**

- `prepare`: overrides `-c` para o servidor MCP `octryx` (comando, argumentos, `env_vars = ["<token_env>"]`, `tool_timeout_sec`) e `notify = ["<octryx_bin>", "hook", "codex", "notify"]`; skills em `.agents/skills/` **no worktree**, com marcador e exclude (F6). Sem `CODEX_HOME` temporário.
- Detector: `OSC 7501` como fonte primária (`working` → `Busy`; `blocked:…:kind=permission` → `NeedsAttention`; `idle` e `done` → `Idle`; `clear` → sem mudança, antecede o `Exited`). `notify` como confirmação de fim de turno, considerando só o `thread-id` principal (o primeiro observado). Tela como fallback.

**Critérios de aceite**

1. Testes do `SpawnPlan`, incluindo a presença obrigatória de `env_vars` com o token.
2. **Fixture gravado de uma sessão real** com a mesma sequência da TASK-B2. Prova parte do X2.
3. Teste do filtro de `thread-id` (notify de uma sub-thread é ignorado).

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B4 — Adapter Antigravity

Base: [relatório do Antigravity](../../../research/harness-antigravity.md) e a decisão D17.

**Especificação**

- `prepare`: `.agents/hooks.json` (`SessionStart`, `PreInvocation`, `Stop` chamando `<octryx_bin> hook antigravity <Evento>`) e `.agents/plugins/octryx/` (config MCP com timeout em ms e skills), **no worktree**, com marcador e exclude. Se já existir um `.agents/hooks.json` sem marcador, **não sobrescreve**: o plano registra um aviso em `warnings` e o detector passa a usar a tela também para `Busy`/`Idle`.
- Detector: `PreInvocation` → `Busy`, `Stop` → `Idle`; `NeedsAttention` pela tela (padrões do relatório); `Exited` pelo processo. Payload em camelCase (`conversationId`).

**Critérios de aceite**

1. Testes do `SpawnPlan` com e sem `.agents/hooks.json` pré-existente do usuário.
2. **Fixture gravado de uma sessão real** com a mesma sequência das outras. Prova parte do X2.
3. `cleanup` deixa o worktree exatamente como estava (incluindo quando o usuário já tinha `.agents/`).

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

---

## Pool (`assignee: any`, regra de reivindicação no `plan.md`)

### TASK-C1 — Pendências da Fase 1: D21, D22 e D23

**Especificação**

- **D21:** transições `cancelled` a partir de `ASSIGNED`, `CHANGES_REQUESTED`, `BLOCKED` e `ESCALATED` (ator `Core` ou `Human`) na máquina de estados, com testes; o teste exaustivo de transições inválidas continua passando com a tabela nova.
- **D22:** o daemon publica um evento de pedido (`requests.task.create`, `requests.task.assign`, `requests.task.cancel`) com `source` do solicitante (`human` pela Control API) **na mesma transação** do evento de transição, e o evento de transição leva `causation_id` apontando para o pedido. Pedidos recusados (validação, transição inválida, CAS) também são registrados, com o motivo, sem evento de transição.
- **D23:** `octryx init` cria `octryx.toml` no diretório atual com o formato da §17 da arquitetura (perfis `claude`, `codex`, `agy` e `cursor` com `command = "agent"`), recusa sobrescrever sem `--force`; tipos de configuração com `serde` + `toml` num módulo `config` do `octryx-core` (dependência `toml` já declarada), com teste de ida e volta.

**Critérios de aceite**

1. Testes para cada item acima.
2. `scripts/check.sh` passando.
3. Schemas regenerados se algum tipo público mudar.

**Caminhos permitidos:** `crates/octryx-core/src/state.rs`, `crates/octryx-core/src/config.rs` (novo), `crates/octryx-core/src/lib.rs` (só a linha do módulo e a reexportação), `crates/octryx-core/tests/**`, `crates/octryxd/**`, `crates/octryx-cli/**`, `schemas/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-C2 — Relatório da EXEC-003

**Depende de:** todas as outras tarefas em `SUBMITTED` ou `APPROVED`.

**Critérios de aceite**

1. `docs/reports/fase-2a-paralelo.md` com:
   - resumo de cada trilha, APIs principais e o que a EXEC-004 precisa ligar (pty ↔ adapters ↔ bus ↔ daemon);
   - tabela X1–X5 com a evidência de cada um (o X3 e o X5 ficam "a confirmar pelo lead no merge");
   - divergências em relação à arquitetura e propostas para o lead;
   - **aprendizados do protocolo paralelo**: conflitos ou sobrescritas no `status.yml`, disputas de reivindicação, esperas por dependência, o que mudaria no protocolo e o que isso indica para o desenho do Core.
2. Nenhuma alteração em `architecture.md`.

**Caminhos permitidos:** `docs/reports/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

# EXEC-004 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`docs/architecture.md`](../../../architecture.md) §9 (sessões, adapters, requisitos do PTY, registro de sessões), §10 (comunicação reativa), §12 (entrada, comandos, visualização), §15 (identidade das sessões); o contrato em `crates/octryx-core/src/api.rs`; o [relatório da EXEC-003](../../../reports/fase-2a-paralelo.md); o spike `spikes/pty-lab/src/bin/mini-mux.rs` (troca de sessão com prefixo, pode ser reaproveitado copiando).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| G1 | O contrato `octryx_core::api` é a única interface entre daemon e CLI. Nenhuma trilha altera `octryx-core`. |
| G2 | Perfis vêm do `octryx.toml` do `workdir` (`octryx_core::config`), com os padrões de `octryx init` quando o arquivo não existe. Perfil → adapter: `claude` → `claude-code`, `codex` → `codex`, `agy` → `antigravity`, qualquer outro → `pty-generic`. O perfil `cursor` usa `pty-generic` nesta fase. |
| G3 | Token de sessão: UUID v4 gerado pelo daemon, passado no ambiente como `OCTRYX_SESSION_TOKEN`; `hook.report` só é aceito com token válido de sessão viva. O token nunca aparece em logs, eventos ou no registro. |
| G4 | `session_dir` = `<data_dir>/sessions/<session_id>/` (permissão `0700`), removido no fim da sessão junto com o `cleanup` do adapter. |
| G5 | Detecção de tela: o daemon chama `on_screen` do detector depois de cada rajada de saída (quando a saída para por ~150 ms) e `on_silence` com o tempo sem saída. Sem laço de polling fixo: use temporizadores que reiniciam a cada saída. |
| G6 | Estados publicados só quando mudam (deduplicação pelo estado; ver `plan.md`). |
| G7 | A CLI nunca quebra o harness: `octryx hook` sempre sai com código 0 em até 2 s, mesmo com o daemon fora do ar (erros vão para stderr). |
| G8 | O launcher sobe o daemon sozinho se o socket não responder (`octryxd` em segundo plano, desacoplado do terminal, com log em `<data_dir>/octryxd.log`) e espera o `system.ping`. |
| G9 | Tecla de prefixo padrão `Ctrl-]` (D15), configurável por `[ui] prefix_key`. |

---

## Trilha A — daemon (worker `agy-a`)

Caminhos permitidos: `crates/octryxd/**`, `crates/octryx-bus/**`, `crates/octryx-pty/**`.

### TASK-A1 — `SessionService`: subir e supervisionar sessões

**Especificação**

- Serviço no daemon que, dado um `SessionSpawnParams`: carrega o perfil (G2); monta o `SessionSpec` (G3, G4); chama `prepare` e `materialize` do adapter; sobe a `PtySession` pelo `SessionManager` com o ambiente do plano mais os valores de `env` permitidos pelo `env_allow` do perfil (F3), mais `SHELL` explícito; liga o `SessionObserver` ao detector do adapter (`on_output`, `on_osc`, `on_exit`, mais G5).
- Mantém o estado de cada sessão em memória e publica no bus, com `source: core`: `agents.<id>.spawned` (`AgentSpawnedPayload`), `agents.<id>.state_changed` (`AgentStateChangedPayload`, G6) e `agents.<id>.exited` (`AgentExitedPayload`).
- No fim da sessão (saída, kill ou desligamento do daemon): `cleanup` do adapter, remove o `session_dir`, publica `exited`.
- Correções pendentes do `octryx-pty` (EXEC-003): sobrescrever o `SHELL` injetado pelo `portable-pty` com o valor do plano; esconder `set_simulated_client_connected` da API pública (`#[doc(hidden)]` ou só em testes).

**Critérios de aceite**

1. Teste de integração com um harness falso (script próprio nos testes do daemon que imprime um prompt, `OSC 7501` e encerra sob comando): `spawned` → `state_changed` (Idle/Busy/NeedsAttention) → `exited`, com eventos no bus na ordem certa e sem estados repetidos.
2. O processo filho recebe só as variáveis do plano e do `env_allow` (teste com variável proibida no `env` do pedido).
3. `session_dir` e arquivos do adapter no worktree removidos no fim; nenhum órfão.
4. Token não aparece em nenhum evento publicado (teste).
5. Correções do `octryx-pty` com testes.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-A2 — Control API de sessões e `attach`

**Especificação**

- Métodos `session.spawn`, `session.list`, `session.get`, `session.kill` e `hook.report` com os tipos e códigos de erro de `octryx_core::api`.
- `hook.report`: identifica a sessão pelo token (G3), chama `parse_hook` e `on_hook` do adapter e publica a mudança, se houver.
- `session.attach`: responde `SessionInfo`, envia um `AttachFrame::Data` com o redesenho e passa a repassar a saída ao vivo; recebe `Data` (teclado), `Resize`, `Focus` e `Detach`; envia `State` a cada mudança e `Exit` no fim. Vários clientes por sessão; `Detach` ou queda do cliente não encerram a sessão.

**Critérios de aceite**

1. Testes de cada método, incluindo os quatro códigos de erro de sessão.
2. `hook.report` com token inválido é recusado; com token válido, um `Stop` do Claude Code (payload real dos fixtures do `octryx-adapters`) muda o estado para `Idle`.
3. `attach` de dois clientes: os dois recebem a mesma saída; `Data` de um chega ao processo; `Resize` + `Focus` redimensionam o PTY; `Detach` de um não afeta o outro; o `Exit` chega aos dois quando o processo termina.
4. Frame inválido do cliente encerra só aquela conexão, sem derrubar o daemon nem a sessão.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-A3 — Registro de sessões (D25)

**Especificação**

- Projeção `sessions` no `octryx-bus` (migração nova), alimentada pelos eventos `agents.*`, reconstruível a partir do log como a `task_state` (incluindo o `--rebuild-projections`).
- `session.list` e `session.get` leem a projeção (sessões ativas e encerradas, com `include_exited`), combinada com os dados vivos (`attached_clients`, `pid`).
- Métricas por sessão derivadas dos eventos: tempo em cada estado, número de turnos (entradas em `Busy`), número de mudanças por fonte (`StateSource`). Expostas num campo novo **dentro do daemon** (por exemplo, um método `session.metrics` ou um campo extra em `session.get`), documentado no relatório. Não altera `SessionInfo`.
- Ao iniciar, sessões que estavam vivas antes de uma queda do daemon são marcadas como encerradas com `end_reason: daemon_restart`.

**Critérios de aceite**

1. Reconstrução da projeção a partir do log produz o mesmo resultado (teste).
2. Reinício do daemon com uma sessão viva: depois de subir de novo, ela aparece encerrada com `daemon_restart`.
3. Teste das métricas com uma sequência de eventos conhecida.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## Trilha B — CLI e adapters (worker `grok-b`)

Caminhos permitidos: `crates/octryx-cli/**`, `crates/octryx-adapters/**`.

### TASK-B1 — Ajustes nos adapters e harness falso

**Especificação**

- `Deduping` passa a comparar só o estado (G6); teste com o fixture do Codex, que hoje emite `idle` três vezes.
- Antigravity: testar empiricamente se `agy --settings` aceita a pasta confiável **só para a sessão** (por exemplo `trustedWorkspaces` ou chave equivalente no JSON inline), sem gravar na config global. Se funcionar, o adapter passa a incluir isso no plano; se não, registrar no aviso do plano e no README do crate.
- `SHELL` explícito no `env` dos planos dos três adapters.
- **Harness falso** para os testes da CLI: `crates/octryx-cli/tests/fixtures/fake_harness.py`, que desenha um prompt, responde a uma linha digitada emitindo `OSC 7501` working → idle, mostra um "pedido de permissão" (`OSC 7501 blocked:…:kind=permission` + texto) quando recebe `perm`, e encerra com `exit`.

**Critérios de aceite**

1. Testes da deduplicação e do `SHELL`.
2. Resultado do teste do `agy` documentado (com o comando e a saída, sanitizados).
3. Harness falso com teste próprio.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

### TASK-B2 — Comandos de sessão e `octryx hook`

**Especificação**

- `octryx spawn <perfil> [--role worker|lead|reviewer] [--workdir <dir>] [--task <id>] [-- <args extras>]`: chama `session.spawn` repassando os valores de ambiente do terminal atual (o daemon filtra pelo `env_allow`) e o tamanho do terminal.
- `octryx sessions [--all]` e `octryx sessions show <id>`; `octryx kill <id> [--grace-ms N]`.
- `octryx hook <harness> <evento>`: lê o JSON do stdin (ou, para `codex notify`, do último argumento), pega o token de `OCTRYX_SESSION_TOKEN` e chama `hook.report`; sempre sai com 0 (G7).
- Saída humana e `--json` em todos.

**Critérios de aceite**

1. Testes dos comandos contra um servidor falso no próprio teste, que fala o contrato `octryx_core::api` (sem depender da Trilha A).
2. `octryx hook` com daemon fora do ar sai com 0 em menos de 2 s (teste cronometrado).
3. `octryx hook codex notify '<json>'` monta o `HookReportParams` com o payload do argumento.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-B3 — `octryx attach`

**Especificação**

- Cliente de terminal: modo raw (`nix::sys::termios`, sem `unsafe`), restauração garantida (inclusive em erro, `SIGTERM` e pânico), tela alternativa, envio do tamanho inicial, `Resize` a cada `SIGWINCH` (via `tokio::signal::unix`), encaminhamento do teclado como `Data` e da saída para o terminal.
- Prefixo `Ctrl-]` (G9): `Ctrl-] d` desconecta; `Ctrl-] Ctrl-]` envia o próprio `Ctrl-]`. Ao receber `Exit`, mostra o código e sai.

**Critérios de aceite**

1. Testes da máquina de estados do prefixo e da codificação do teclado.
2. Teste contra um servidor falso: frames de saída aparecem no stdout; teclado vira `Data`; `Ctrl-] d` envia `Detach` e restaura o terminal; `Exit` encerra com o código.
3. O teste roda o cliente dentro de um PTY (o `octryx-pty` já está declarado como dependência de desenvolvimento da CLI) ou documenta como foi testado manualmente.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-B4 — Launcher `octryx <perfil>` e `shell-init`

**Especificação**

- `octryx claude|codex|agy|cursor|<perfil> [args do harness…]`: sobe o daemon se preciso (G8), cria a sessão **lead** no diretório atual (`session.spawn`), faz `attach` e passa a funcionar como multiplexador:
  - `Ctrl-] 0` volta ao lead; `Ctrl-] 1`…`9` mostram as outras sessões vivas, na ordem de criação;
  - `Ctrl-] l` mostra por cima a lista de sessões com estado;
  - `Ctrl-] d` desconecta sem encerrar nada;
  - `Ctrl-] Ctrl-]` envia o próprio `Ctrl-]`.
- Ao trocar de sessão, desconecta da anterior e conecta na nova (o redesenho vem do daemon).
- Quando o lead termina, o launcher mostra o código e sai (a pausa da run é da Fase 4).
- `octryx shell-init [zsh|bash|fish]` imprime as funções que transformam `claude --octryx`, `codex --octryx` e `agy --octryx` em `octryx <perfil>`, sem alterar o comportamento sem a flag.

**Critérios de aceite**

1. Testes da lógica de troca e de numeração de sessões contra um servidor falso.
2. Teste do `shell-init`: em `zsh -c` e `bash -c`, `claude --octryx --version` chama `octryx claude --version` (com um `octryx` falso no `PATH`) e `claude --version` chama o `claude` original (também falso).
3. Auto-início do daemon testado com um `octryxd` real em `data_dir` temporário (o binário já existe no workspace), sem órfãos ao final.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

---

## Pool (`assignee: any`)

### TASK-C1 — Ponta a ponta da Fase 2

**Depende de:** A1, A2, A3, B1, B2, B3, B4 em `SUBMITTED` ou `APPROVED`. Trabalhe numa branch nova a partir da sua, com o merge da outra trilha **só no seu worktree**: `git merge --no-ff exec/004-<outra>` é permitido **apenas** nesta tarefa e **apenas** na sua branch de trabalho.

**Especificação**

- Teste ponta a ponta automático (`crates/octryx-cli/tests/e2e_fase2.rs`): daemon real em `data_dir` temporário; três sessões com o harness falso (perfis `pty-generic` apontando para ele); estados `Idle → Busy → Idle` e `NeedsAttention` vistos em `agents.*`; `attach` mostra a tela; `hook.report` com o token de uma sessão; `kill` e encerramento do daemon sem órfãos.
- Teste com harnesses reais (`#[ignore]`): `claude`, `codex` e `agy` subindo pelo daemon, cada um chegando a `Idle` pelo adapter correspondente, encerrados sem órfãos. Documentar o resultado, sanitizado.

**Caminhos permitidos:** `crates/octryx-cli/tests/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-C2 — Relatório da EXEC-004

**Depende de:** todas as outras.

`docs/reports/fase-2b-integracao.md`: o que foi construído, como usar (`octryx claude`, `spawn`, `attach`, `sessions`), critério de saída da Fase 2 com evidência, divergências e propostas para a arquitetura, aprendizados do modo não interativo com auto-aprovação.

**Caminhos permitidos:** `docs/reports/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

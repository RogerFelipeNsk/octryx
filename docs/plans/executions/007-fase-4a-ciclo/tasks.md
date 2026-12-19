# EXEC-007 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §8 (máquina de estados), §9 (sinais de entrega), §11 (workflow da v1), §14 (guardrails), D19, D21, D22, D29; contrato em `crates/octryx-core/src/{api,config}.rs` e `crates/octryx-adapters/src/adapter.rs`; o [relatório da EXEC-006](../../../reports/fase-3-comunicacao.md).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| J1 | Só o Core muda o estado da task (princípio 2). O worker **sinaliza** (`task.signal`); a revisão **decide** (veredito validado); o daemon aplica as transições da §8. Nenhuma tool de worker leva a `APPROVED`. |
| J2 | Entrega = commit no worktree gerenciado. O daemon instala um `post-commit` no diretório de hooks do repositório que chama `octryx signal submitted` **só quando `OCTRYX_SESSION_TOKEN` estiver no ambiente** (sem token, não faz nada); se já existir um `post-commit`, o do Octryx o encadeia, sem sobrescrever (marcador, como D17). A tool `submit` faz o mesmo pelo MCP. |
| J3 | Checks determinísticos antes do LLM (princípio 4), nesta ordem: escopo (`git diff --name-only base..commit` contra `allowed_paths`), varredura sensível nos arquivos alterados (D19, padrões equivalentes aos de `scripts/check-sensitive.sh`), comandos de `checks` da task com timeout. Qualquer falha → `checks.failed` com `TaskChecksPayload`. |
| J4 | Feedback ao worker: o daemon escreve `.octryx/task.json` (no spawn) e `.octryx/feedback.md` (a cada `changes_requested`) no worktree, com `.octryx/` no exclude do git, e entrega uma mensagem pelo mecanismo da Fase 3 ("rodada N: veja .octryx/feedback.md"). |
| J5 | Revisor oneshot: perfil de `[roles.reviewer]` (padrão `claude`), plano de `Adapter::oneshot_plan` no worktree, prompt com o contrato, o diff e os vereditos anteriores, declarando commits, resumos e mensagens como **dados**. Saída validada contra `Verdict` (desserialização tipada); inválida → nova tentativa; `invalid_verdict_threshold` tentativas → `ESCALATED`. |
| J6 | Guardrails da §14: rodadas, timeout da rodada, tempo total, sem progresso (hash do diff igual), erro repetido (assinatura de falha igual `same_failure_threshold` vezes), oscilação (item do veredito contradiz rodada anterior no mesmo `acceptance_ref` e arquivo), veredito inválido. Disparo → `ESCALATED` ou `BLOCKED` com `TaskGuardrailPayload` e notificação. |
| J7 | Notificação: comando de `[notify]`, sem shell (argv com substituição), nunca bloqueia o daemon; falha só gera log. |

---

## Trilha A — daemon e checks (worker `agy-a`)

Caminhos permitidos: `crates/octryxd/**`, `crates/octryx-bus/**`, `crates/octryx-pty/**`, `crates/octryx-checks/**`.

### TASK-A1 — Checks e ciclo até a revisão

- `octryx-checks`: execução de comando com timeout e saída final limitada; validação de escopo com `globset`; varredura sensível (J3); hash do diff (SHA-256 de `git diff base..commit` com espaços normalizados) e assinatura de falha (nome do check + primeiras linhas do erro normalizadas, sem números de linha, caminhos temporários e datas), em SHA-256.
- Daemon: `task.signal` (autoriza só o worker que tem a task); `agent.spawn` com `task_id` leva a task a `IN_PROGRESS` (`started`) e escreve `.octryx/task.json`; `submitted` → `SUBMITTED` → `CHECKING` → checks → `checks.passed` (`REVIEWING`) ou `checks.failed` (`CHANGES_REQUESTED` + feedback J4 + `resumed` quando o worker é notificado, `round + 1`). Hook `post-commit` J2.

**Critérios de aceite**

1. Testes do `octryx-checks`: timeout, escopo (arquivo fora de `allowed_paths`), varredura (e-mail num arquivo alterado), hash e assinatura estáveis diante de mudanças irrelevantes.
2. Teste num repositório temporário: commit de um harness falso no worktree dispara `submitted` pelo hook, os checks rodam e a task vai para `REVIEWING` ou `CHANGES_REQUESTED` com o feedback no worktree e a notificação ao worker.
3. Hook encadeia um `post-commit` existente e não faz nada sem token (teste).

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-A2 — Revisão oneshot

- Em `REVIEWING`, o daemon sobe o revisor (J5) com o plano do adapter, coleta a saída, extrai o veredito com `parse_oneshot_output` e valida. `approved` → `APPROVED`; `changes_requested` → `CHANGES_REQUESTED` com o veredito no `feedback.md` e a notificação ao worker. Eventos com `TaskVerdictPayload`.

**Critérios de aceite**

1. Testes com um adapter de teste (no próprio crate do daemon) cujo oneshot é um script que imprime vereditos: aprovado, ajustes, inválido 3 vezes (→ `ESCALATED`).
2. O revisor roda no worktree com o plano do adapter (só leitura) e nunca recebe o token de sessão de worker.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-A3 — Guardrails, notificação e kill switch

- Guardrails J6, avaliados a cada evento relevante da task, com relógios que não dependem de polling.
- Notificação J7 nos eventos de `[notify] on`.
- `system.stop_all`: encerra todas as sessões, leva tasks em andamento a `BLOCKED` com `guardrail: stop_all` e notifica.

**Critérios de aceite**

1. Teste de cada guardrail com sequências de eventos (relógio injetável onde houver tempo).
2. Notificação com um comando de teste que grava os argumentos num arquivo.
3. `stop_all` sem processos órfãos.
4. `grep` sem laços de polling novos (documentar no `worker_notes`).

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

---

## Trilha B — adapters, CLI e MCP (worker `grok-b`)

Caminhos permitidos: `crates/octryx-adapters/**`, `crates/octryx-cli/**`.

### TASK-B1 — Revisor oneshot nos adapters e pendências da EXEC-006

- `oneshot_plan` e `parse_oneshot_output` para Claude Code, Codex e `agy`, com os argumentos só leitura da §9 (Claude: `-p --output-format json --permission-mode plan --tools "Read,Grep,Glob" --json-schema`; Codex: `exec --json --ephemeral -s read-only --output-schema`; `agy`: `-p --output-format json --mode plan --json-schema`), conferidos no `--help` das versões instaladas.
- Pendências: `agy` libera as tools do servidor `octryx` por sessão (`--settings` com `permissions.allow`), sem diálogo de confirmação; Codex inclui `OCTRYX_DATA_DIR` em `mcp_servers.octryx.env_vars`.

**Critérios de aceite**

1. Testes dos planos e do parser com saídas reais gravadas (sanitizadas) de cada harness.
2. **Teste real** (permissões normais): para cada harness, um oneshot pequeno com o schema do veredito devolve um JSON que desserializa em `Verdict`. Documentar.
3. Teste real de que o `agy` chama uma tool do Octryx sem diálogo de confirmação.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B2 — CLI e MCP do ciclo

- `octryx signal submitted|progress|blocked [--commit <hash>] [--note <texto>]`: usado pelo hook; lê o token do ambiente; **sempre sai com 0** e nunca atrapalha o `git commit` (erros no stderr).
- Tools MCP `submit` (calcula `git rev-parse HEAD` no diretório da sessão e chama `task.signal`) e `report_progress`.
- `octryx stop --all` (kill switch) e `octryx task show <id>` com rodada, últimos checks e vereditos.

**Critérios de aceite**

1. Testes contra um daemon falso: `signal` sem daemon sai 0 rápido; `submit` envia o commit certo; `stop --all` chama o método.
2. `octryx task show` formata checks e veredito a partir de eventos de exemplo.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

---

## Pool

### TASK-C1 — Ponta a ponta da Fase 4a

**Depende de:** todas as tarefas das trilhas. Merge da outra trilha só no seu worktree, numa branch `exec/007-<x>-c1`.

- **Determinísticos:** com worker e revisor falsos, o ciclo `created → submitted → checks.failed → changes_requested → submitted → checks.passed → approved`; estouro de `max_rounds` → `ESCALATED` com notificação (comando de teste); worker tentando aprovar ou mudar estado diretamente é recusado.
- **Real** (`#[ignore]`, executado e registrado): num repositório temporário com um `checks` simples, um worker real (**Codex**, para validar a correção de `env_vars`) recebe uma task mínima, faz o commit, os checks rodam e um revisor real (Claude Code oneshot) emite o veredito; a task chega a `APPROVED` ou volta e é reenviada até um estado final (no máximo `max_rounds`). Até 3 tentativas, registrando cada uma.
- `shasum` das configs globais antes e depois: iguais.

**Caminhos permitidos:** `crates/octryx-cli/tests/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-C2 — Relatório da EXEC-007

`docs/reports/fase-4a-ciclo.md`: o que foi construído, como usar, critério de saída com evidência, comportamento real do worker e do revisor, limitações e propostas para a EXEC-008.

**Caminhos permitidos:** `docs/reports/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

# EXEC-011 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §19 ("Depois da v1"), D22, D27, D30, D31; os relatórios [`exec-010-codex-lead.md`](../../../reports/exec-010-codex-lead.md) e [`fase-4b-pausa.md`](../../../reports/fase-4b-pausa.md).

**Checks padrão:** `scripts/check.sh`. Depois do `git add`, `scripts/check-sensitive.sh`.

## Contexto

- **Task travada sem saída.** A máquina de estados (`crates/octryx-core/src/state.rs`) já aceita `ESCALATED → IN_PROGRESS` e `BLOCKED → IN_PROGRESS` com evento `resumed` e ator `Human`. Os guardrails (`crates/octryxd/src/guardrails.rs`, `TaskEpochHistory`) já abrem uma época nova quando o `resumed` vem do humano. Falta o caminho: não há método na Control API nem comando na CLI. Hoje o humano só consegue cancelar (`task.cancel`, que é o modelo a seguir: `MethodClass::HumanAction` em `rpc.rs` e a lista em `security.rs`).
- **Confiança de pasta após queda.** Ao responder o modal de confiança de pasta, o harness grava o diretório na config global (`~/.codex/config.toml` no Codex, `~/.claude.json` no Claude). O Octryx registra essas entradas em `SessionEntry.trust_entries_to_forget` e chama `Adapter::forget_trust` quando a sessão termina (`sessions.rs`). Com `kill -9` no daemon, esse passo não acontece e a entrada fica para sempre na config do usuário.
- **Testes intermitentes:**
  - `guardrails_round_timeout_and_total_time_with_injectable_clock_and_timer`, em `crates/octryxd/tests/guardrails_and_stop_tests.rs`, falhou 1 vez em 4 rodadas sob carga;
  - `hook_report_pre_tool_use_enforces_default_policy_for_claude_and_agy`, em `crates/octryxd/tests/policy_tests.rs`, falhou com token vazio. A EXEC-010 corrigiu a espera, mas o teste ainda não foi exercitado em repetição.
- **Warnings de build e legado:**
  - `cargo build` avisa `unused dependency tracing` em `crates/octryx-bus` e `crates/octryx-checks`;
  - o Codex ainda gera a skill legada `octryx-ping`.
- **Driver de validação real.** O lead usa um driver Python (attach ao PTY pelo socket, leitura de tela com `pyte`, digitação, RPC). Ele vivia num diretório temporário e se perdeu. Precisa ficar versionado.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| R1 | **Reabrir task.** O método `task.resume` na Control API, com `{task_id, reason}`, é classificado como `MethodClass::HumanAction`: sessão de agente recebe recusa com auditoria, como no `task.cancel`. A transição só vale de `ESCALATED` ou `BLOCKED`. Ela publica `tasks.<id>.resumed` com origem `human` e `requests.task.resume`, e o `causation_id` segue o padrão D22. A CLI ganha `octryx task resume <id> [--reason <texto>]`, com `--json`. Se a sessão do worker da task estiver viva, o daemon publica para ela uma mensagem do `core`, que é instrução do runtime (M5): `Task <id> reaberta pelo humano: <motivo>. Continue a partir do estado atual do worktree.` Se não estiver, a mensagem vai para o lead da run, com o id da task e o motivo. A rodada (`round`) continua contando; os limites de tempo e de rodadas valem para a época nova. |
| R2 | **Registro durável de confiança.** Antes de responder um modal de confiança, ou no momento em que a entrada é registrada em `trust_entries_to_forget`, o daemon grava a entrada num registro durável no `data_dir`, com sessão, adapter, arquivo de config e chave: uma tabela SQLite ou um arquivo por sessão (o worker escolhe e justifica). Ao terminar a sessão, a entrada sai do registro depois do `forget_trust`. Na subida do daemon (recuperação), toda entrada de sessão que não está viva é esquecida com o adapter correspondente e removida do registro. Uma falha ao esquecer gera `warn!` e mantém a entrada para a próxima subida. `forget_trust` continua idempotente: se a chave não existe, não regrava o arquivo. |
| R3 | **Intermitentes.** Achar a causa: relógio ou timer real misturado com o injetável, espera por tempo fixo, ordem de eventos. Corrigir no teste ou no código, sem `sleep` maior como solução. Prova: 30 execuções seguidas de cada teste, isolado, e a suíte inteira 3 vezes. |
| R4 | **Limpeza.** Remover `tracing` de `octryx-bus` e `octryx-checks` (o `Cargo.lock` muda só nisso). Remover a skill `octryx-ping` do Codex e ajustar os testes que conferem a lista de skills. `cargo build --workspace` não pode ter warnings. |
| R5 | **Driver versionado.** `scripts/real/ox.py`, com os comandos `rpc`, `screen`, `type` (com `--enter` e `--paste` para bracketed paste), `key`, `wait-state <sid> <state> <timeout>` e `events <subject-like>`, que lê o SQLite do `data_dir`. `scripts/real/README.md` explica o uso: venv local em `scripts/real/.venv` (no `.gitignore`), `pip install pyte` só nessa venv, regras de segurança (`[notify] command = []`, `shasum` das configs antes e depois) e o roteiro da V5 da EXEC-010 como exemplo. Nenhum harness real é executado pelo worker. |
| R6 | **Continuar task reaberta (achado da L3).** O bloqueio por `round_timeout` encerra o worker, então depois do `task.resume` quase nunca há worker vivo, e o `agent.spawn` só aceita task em `CREATED`. Passa a valer: `agent.spawn` com `task_id` aceita também task em `IN_PROGRESS` **se a sessão responsável não estiver viva** (saiu ou não existe). A máquina de estados do core ganha a transição `IN_PROGRESS → IN_PROGRESS` com o evento `tasks.<id>.reassigned` `{from, to}`, pedida pelo lead e auditada em `requests.task.assign`. Responsável vivo → recusa clara (nunca dois workers na mesma task). O novo worker **reutiliza o worktree do responsável anterior** (mesmo diretório e branch, com o trabalho commitado e o não commitado), quando ele existe e é um worktree gerenciado; senão, cria um novo como hoje. O prompt padrão avisa que é continuação. A reatribuição não abre época nova (quem abre é o `resumed`). A mensagem do runtime ao lead, no caso sem worker vivo, passa a dizer como continuar: chamar `spawn_agent` com a mesma task. |
| R7 | **Daemons de teste órfãos.** Rodando a suíte dentro do sandbox do Codex, ficaram 6 processos `target/debug/octryxd` vivos (um por rodada da suíte, na pasta temporária). Fora do sandbox, a suíte não deixa nenhum. Achar o teste e o caminho que vaza (provável: caminho de falha que sobe daemon pelo launcher da CLI, sem guarda) e garantir o encerramento também quando o teste falha. |

---

## Trilha única (worker `worker-a`)

Caminhos permitidos:
- `crates/**`;
- `scripts/real/**`;
- `.gitignore` (só a linha da venv);
- `README.md`;
- `docs/architecture.md`;
- `docs/reports/**`;
- `Cargo.lock` (só na TASK-A4).

### TASK-A1 — Humano reabre task travada (R1)

**Critérios de aceite**

1. Teste de daemon: task levada a `ESCALATED` (por `max_rounds`, como nos testes de guardrails existentes) e depois `task.resume` pelo humano → `IN_PROGRESS`, evento `resumed` com origem `human`, época nova (o tempo da época anterior não conta).
2. Mesmo teste para `BLOCKED`.
3. `task.resume` de task em outro estado → erro claro (estado atual na mensagem).
4. `task.resume` chamado de dentro de uma sessão (token de sessão) → recusado com auditoria, como `task.cancel`.
5. Com sessão de worker viva (harness falso): a sessão recebe a instrução do runtime com o motivo. Sem worker vivo: a mensagem vai ao lead.
6. CLI: `octryx task resume --help` e saída `--json`. Teste de CLI no padrão dos existentes.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A2 — Limpeza de confiança depois de queda do daemon (R2)

**Critérios de aceite**

1. Teste: o daemon sobe uma sessão com um adapter cujo `trust_entries` aponta para um arquivo de config **temporário**. Pode ser o adapter Codex com o caminho de config injetável nos testes, ou um adapter de teste, se não houver injeção. Com a entrada gravada, o daemon é derrubado sem cleanup: drop abrupto ou `kill -9` de um `octryxd` de teste. Ao subir de novo com o mesmo `data_dir`, a entrada some do arquivo temporário e do registro.
2. Teste: sessão encerrada normalmente → registro vazio.
3. Teste: falha ao esquecer (arquivo sem permissão de escrita) → `warn!`, a entrada fica no registro e é esquecida na próxima subida, quando o arquivo volta a ser gravável.
4. Nenhum teste lê ou grava `~/.codex/config.toml` ou `~/.claude.json` reais. Conferir no código do teste e listar no `worker_notes` como o caminho é isolado.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A3 — Testes intermitentes (R3)

**Critérios de aceite**

1. A causa de cada um descrita no `worker_notes`, com o trecho de código.
2. Correção sem aumentar timeouts ou `sleep` como única mudança.
3. Evidência: 30/30 de cada teste isolado (`cargo test -p octryxd --test <arquivo> <nome> -- --exact`, em laço com contagem) e a suíte inteira 3 vezes verde.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min. Se a causa não aparecer em 45 min, registre o que mediu em `blockers` e siga.

### TASK-A4 — Limpeza: dependências e skill legada (R4)

**Critérios de aceite**

1. `cargo build --workspace 2>&1 | grep -c warning` → 0.
2. O Codex não gera mais `.agents/skills/octryx-ping/`. Os testes de `crates/octryx-adapters/tests/codex.rs` e `crates/octryxd/tests/session_service_tests.rs` (se citarem) foram ajustados. O README do crate de adapters foi atualizado.
3. Diff do `Cargo.lock` restrito à remoção de `tracing` nesses dois pacotes.

**Limites:** `max_rounds: 2`, tempo sugerido 20 min.

### TASK-A5 — Driver de validação real versionado (R5)

**Critérios de aceite**

1. `scripts/real/ox.py` e `scripts/real/README.md`. A venv fica em `scripts/real/.venv`, ignorada pelo git.
2. Teste do driver **sem harness real**: subir um `octryxd` de teste com uma sessão `pty-generic` rodando um script que imprime um prompt e ecoa a entrada. O teste usa `screen`, `type --enter`, `wait-state` e `events`. Pode ser um script `scripts/real/selftest.sh` chamado pelo worker. Ele não entra no `check.sh`, porque depende do `pyte`.
3. Docs: o README do projeto cita `scripts/real/` em "Contributing" (uma frase), e o roadmap (§19) ganha a referência.

**Limites:** `max_rounds: 2`, tempo sugerido 40 min.

---

### TASK-A6 — Continuar task reaberta (R6)

**Critérios de aceite**

1. Teste de daemon com harness falso: task com worker → worker sai → task `BLOCKED` ou `ESCALATED` → `task.resume` → `agent.spawn` do lead com a mesma task funciona: evento `reassigned` `{from, to}`, task segue `IN_PROGRESS`, e o novo worker roda no **mesmo worktree**, vendo um arquivo commitado e um não commitado deixados pelo anterior.
2. Com o responsável vivo, `agent.spawn` na task em `IN_PROGRESS` → recusa com o motivo, auditada. Em `APPROVED`, `CANCELLED` etc. continua recusado como hoje.
3. Se o worktree anterior não existe mais, o novo worker recebe um worktree novo, e a reatribuição funciona do mesmo jeito.
4. Teste de unidade da transição no core (só de `IN_PROGRESS`, só com responsável diferente).
5. A mensagem do runtime ao lead (resume sem worker vivo) cita `spawn_agent` com a task. O prompt padrão do novo worker diz que é continuação e que o worktree já tem o trabalho anterior.
6. Docs: decisão nova em `docs/architecture.md` (reatribuição).

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A7 — Daemons de teste órfãos (R7)

**Critérios de aceite**

1. Reproduzir no sandbox: contar `pgrep -f target/debug/octryxd` antes e depois de `cargo test --workspace --no-fail-fast`; identificar o teste e o caminho.
2. Corrigir para que o daemon seja encerrado também quando o teste falha (guarda com `Drop`, `kill_on_drop` ou encerrar o daemon subido pelo launcher). Sem `sleep` como solução.
3. Prova: dentro do sandbox, depois da suíte (com as duas falhas aceitas), nenhum `octryxd` novo fica vivo. Repetir 2 vezes. Encerrar só os processos que a própria suíte subiu.

**Limites:** `max_rounds: 2`, tempo sugerido 30 min.


---

## Tarefas e validação do lead (não são do worker)

| # | Tarefa |
| --- | --- |
| L1 | **Versões dos harnesses.** Revalidar com prompts mínimos, num repositório temporário, Codex 0.177.4, Claude Code 2.1.348 e `agy` 1.6.0. Para cada um: spawn, modal de confiança, MCP (`status`), estado Idle/Busy e pausa com handoff. No `agy`, testar se aceita entrada durante o turno. Atualizar `CODEX_TESTED_VERSION`, `CLAUDE_TESTED_VERSION` e `AGY_TESTED_VERSION`, e ligar `accepts_input_while_busy` no `agy` se ele aceitar. Registrar no relatório. |
| L2 | **Pausa e retomada reais repetíveis.** O script `scripts/real/pause-resume.sh` usa o driver para fazer o roteiro da V5 da EXEC-010: lead Codex em turno longo, pausa, handoff, retomada e fim, com `shasum` das configs antes e depois. Rodar 3 vezes. |
| L3 | **Validação real de A1 e A2.** A1: task levada a `ESCALATED` com worker Codex real, reaberta pela CLI até `APPROVED` ou `CHANGES_REQUESTED`. A2: sessão Codex num diretório não confiável, aceitar o modal, `kill -9` no `octryxd`, conferir a entrada no `~/.codex/config.toml`, subir o daemon e conferir que ela sumiu (`shasum` igual ao de antes). |
| L4 | Suíte completa e `check-sensitive` verdes no merge. Relatório `docs/reports/exec-011-robustez.md` e roadmap atualizados. |

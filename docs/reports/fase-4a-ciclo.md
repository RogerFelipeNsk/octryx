# Fase 4a — Ciclo de Execução, Checks, Revisão Oneshot e Guardrails (`EXEC-007`)

Relatório da execução **EXEC-007**, realizada na branch de integração `exec/007-a-c1` (a partir de `exec/007-a` + merge de `exec/007-b`), fechando a primeira metade da Fase 4: o ciclo completo `task.signal` / hook `post-commit` → `octryx-checks` → revisor oneshot → guardrails → notificação sem shell → kill switch (`system.stop_all`).

## 1. O que foi construído

- **Checks determinísticos (`crates/octryx-checks`, `f4efa4b`)**:
  - Executor de comandos com isolamento por grupo de processo (`process_group(0)`, encerramento por `kill -KILL -pgid` sem polling via `mpsc::sync_channel::recv_timeout`), cauda limitada por `checks.output_tail_lines` e sanitizada contra segredos.
  - Validação de escopo com `globset` sobre `git -c core.quotepath=false diff --name-only <base>..HEAD` e varredura de conteúdo sensível equivalente a `scripts/check-sensitive.sh` (D19).
  - Cálculo de `diff_hash` (ignorando linhas `index <hash>..<hash>` para detecção de falta de progresso) e `failure_signature` (normalizando datas, durações, caminhos temporários/home e números de linha).
- **Ciclo do daemon até a revisão (`octryxd`, `f4efa4b`, `c6ba99b`)**:
  - `CoreService`: transições canônicas `start_task`, `submit_task`, `begin_checking`, `record_checks_passed`, `record_checks_failed`, `resume_task_from_changes`, `block_task_from_worker`, `record_verdict_approved`, `record_verdict_changes_requested` e `escalate_task`.
  - `SessionService`: `agent.spawn` / `session.spawn` com `task_id` transiciona a task para `IN_PROGRESS` (`round = 1`), grava `.octryx/task.json` (excluído via `.git/info/exclude`) e instala hook `post-commit` com marcador, encadeando hook pré-existente e disparando `octryx signal submitted` apenas quando `OCTRYX_SESSION_TOKEN` está definido.
  - Pipeline assíncrono: `task.signal` responde imediatamente após registrar `SUBMITTED` e executa `CHECKING` em segundo plano. Falhas em checks reconduzem para `IN_PROGRESS`, gravam `.octryx/feedback.md` e entregam aviso via caixa de entrada (Fase 3).
  - Revisão oneshot em `REVIEWING`: executa `Adapter::oneshot_plan` em `session_dir` isolado (`0o700`), com `env_clear()`, `env_allow` e remoção explícita de `OCTRYX_SESSION_TOKEN` e `OCTRYX_DATA_DIR`, validando a saída JSON contra `verdict.schema.json` (`Verdict`). Saídas inválidas são repetidas até `guardrails.invalid_verdict_threshold` antes de escalar para `ESCALATED`. Vereditos `changes_requested` gravam `.octryx/feedback.md` e retomam a rodada seguinte notificando o worker.
- **Guardrails, notificação e kill switch (`octryxd::guardrails`, `2ec410b`)**:
  - `TaskEpochHistory` (época reiniciada apenas em retomada humana), `evaluate_in_progress_time` (`round_timeout`, `total_time` com `Clock` injetável), `evaluate_post_checks` (`no_progress`, `repeated_failure`, `max_rounds`, `total_time`) e `evaluate_post_verdict_changes` (`oscillation` por contradição no mesmo `(acceptance_ref, file)` ou vai-e-volta de veredito, `max_rounds`, `total_time`).
  - Watchdog temporal por task em `tokio::select!` com `sleep_until` + `Notify` de atividade (sem laços de polling).
  - Notificação `[notify]` (J7) sem shell (`tokio::process::Command::new` direto sobre `argv`, substituindo `{title}` e `{message}` nos eventos `escalated`, `blocked`, `approved`).
  - `system.stop_all`: encerra PGIDs de checks/revisor em andamento, aborta ciclos/watchdogs, encerra todas as sessões PTY sem órfãos e bloqueia tasks ativas (`BLOCKED`, guardrail `stop_all`).
- **Adapters oneshot, CLI e MCP (`exec/007-b`: `82f0e07`, `72bde7d`)**:
  - `Adapter::oneshot_plan` e `parse_oneshot_output` em `claude-code` (`--json-schema` inline), `codex` (`--output-schema` em arquivo com `required` fechado sobre todas as chaves, `--skip-git-repo-check`, `--ignore-user-config`) e `agy` (`--json-schema` em arquivo).
  - Correções da EXEC-006: `agy` recebe `permissions.allow` cobrindo as tools MCP do Octryx (sem diálogo interativo); `codex` inclui `OCTRYX_DATA_DIR` em `mcp_servers.octryx.env_vars`.
  - CLI e MCP: `octryx signal submitted|progress|blocked` (sempre saída `0`, timeout curto para não travar commits), tools MCP de worker `submit` (`git rev-parse HEAD`) e `report_progress`, `octryx stop --all` e `octryx task show <id>`.
- **Suíte E2E da Fase 4a (`crates/octryx-cli/tests/e2e_fase4a.rs`, `bd54e29`)**:
  - 3 testes determinísticos cobrindo X1, X2 e X3.
  - 1 teste real (`#[ignore]`) cobrindo X4 e X5 com worker `codex` real + revisor oneshot `claude` real e guarda `shasum` das configurações globais.

## 2. Como usar

Em um repositório Git inicializado com `octryx init` (com `octryx.toml` versionado na branch base da task para que `git diff <base>..HEAD` não o acuse fora de escopo):

```toml
[guardrails]
max_rounds = 3
same_failure_threshold = 2
invalid_verdict_threshold = 3

[roles.reviewer]
profile = "claude"
mode = "oneshot"

[notify]
command = ["osascript", "-e", "display notification \"{message}\" with title \"{title}\""]
on = ["escalated", "blocked", "approved"]
```

Operação básica via CLI / daemon:

```bash
octryxd --data-dir /tmp/octryx-run &
octryx --data-dir /tmp/octryx-run task create -f task.json
octryx --data-dir /tmp/octryx-run spawn claude --role lead --managed-worktree --workdir .
octryx --data-dir /tmp/octryx-run task show <task_id>
octryx --data-dir /tmp/octryx-run stop --all
```

Durante a execução em worktree gerenciado, o worker pode apenas editar os caminhos em `allowed_paths` e entregar via `git commit` (hook `post-commit`) ou via tool MCP `submit` / `octryx signal submitted`, além de reportar progresso informativo com `report_progress`.

## 3. Critérios de saída (`X1`–`X5`)

| Critério | Cobertura e resultado observado | Evidência |
| :--- | :--- | :--- |
| **X1** — Ciclo completo (`checks.failed` → `changes_requested` → `approved`) | Passou determinísticamente: 1º commit falha no check e entrega `.octryx/feedback.md` via inbox; 2º `submit` passa checks e recebe `changes_requested` (rodada 3); 3º commit passa checks e recebe `approved`, disparo `[notify]` e saída completa em `octryx task show` (texto e `--json`). | `bd54e29` (`deterministic_cycle_checks_fail_changes_requested_then_approved_and_task_show`) |
| **X2** — Estouro de `max_rounds` (`ESCALATED`) + `stop --all` (`BLOCKED`) + notificação | Passou: task com `limits.max_rounds = 1` escala para `ESCALATED` após `changes_requested`; task ativa vai a `BLOCKED` em `octryx stop --all`; `[notify]` registra ambos os eventos; zero sessões ativas e `!pgrep_group(daemon_pid)`. | `bd54e29` (`deterministic_max_rounds_escalates_and_stop_all_blocks_with_notification`), `2ec410b` |
| **X3** — Isolamento de autorização do worker | Passou: catálogo MCP do worker omite `create_task`, `spawn_agent` e métodos de revisão/aprovação; chamadas diretas via MCP e JSON-RPC bruto com token de worker retornam `ERR_FORBIDDEN` (`-32004`), commits inexistentes são rejeitados e a task segue `IN_PROGRESS`. | `bd54e29` (`deterministic_worker_cannot_mutate_task_state_directly_or_approve`), `f4efa4b` |
| **X4** — Ciclo real (worker `codex` + revisor `claude`) até estado final | Passou na tentativa 1 em **41,69 s** (`terminal=Some("APPROVED")`): worker `codex` (permissões normais) corrigiu `soma(a, b)` em `src/lib.rs`, executou `cargo test --offline` (`1 passed`), confirmou `git add`/`git commit` local via `octryx attach`, hook `post-commit` acionou `checks.passed` e revisor oneshot `claude` aprovou. | `bd54e29` (`real_codex_worker_and_claude_reviewer_full_cycle`), `82f0e07` |
| **X5** — Sem novos laços de polling e `shasum` preservado | Confirmado: `grep -rnE "sleep\(|interval\(|try_wait"` em `octryxd/src/` e `octryx-checks/src/` sem novos laços de polling (watchdog usa `sleep_until` + `Notify`); `shasum -a 256` antes e depois idênticos em `/Users/example/.claude.json`, `/Users/example/.codex/config.toml` e `/Users/example/.gemini/antigravity-cli/settings.json`. | `2ec410b`, `bd54e29`, `scripts/check.sh` (exit 0) |

## 4. Comportamento real observado dos harnesses

- **Claude Code (`claude 2.1.329`, oneshot)**: exige schema inline em `--json-schema`; respondeu JSON estruturado válido em `8.3s` nos testes unitários da Trilha B (`82f0e07`) e aprovou o diff real do worker Codex no E2E (`bd54e29`) com `env_clear()` e sem `OCTRYX_SESSION_TOKEN` no ambiente.
- **Codex CLI (`codex-cli 0.171.0`, worker e oneshot)**:
  - Como revisor oneshot (`82f0e07`): precisa `--output-schema` em arquivo com `required` contendo todas as propriedades, `--skip-git-repo-check` e `--ignore-user-config` para não carregar MCPs globais com `AuthRequired`.
  - Como worker em PTY (`bd54e29`): exige `TERM` interativo (ex.: `xterm-256color`) no ambiente herdado pela sessão; com `TERM=dumb` o harness trava no aviso `Continue anyway? [y/N]`.
  - Dentro de um worktree Git vinculado (`.git` apontando para `<repo-principal>/.git/worktrees/...`), `-s workspace-write` permite editar os arquivos e rodar `cargo test --offline` livremente, mas solicita confirmação interativa ao executar `git add`/`git commit` porque os metadados `.git/worktrees` ficam fora da raiz do worktree. Além disso, a chamada da tool MCP `octryx.submit` exibe prompt de permissão padrão no Codex; quando o hook `post-commit` já está instalado, o próprio `git commit` conclui a entrega de forma automática antes mesmo da confirmação da tool MCP.
- **Antigravity (`agy 1.5.13`, Trilha B / `82f0e07`)**: `permissions.allow` eliminou o diálogo de confirmação ao chamar tools `octryx` (`16.7s`), e o modo oneshot com `--json-schema` em arquivo retornou `approved` em `23.0s`.

## 5. Lições técnicas e limitações para a EXEC-008

1. **Hook `git commit` dentro de `#[tokio::test]` single-thread**: chamadas síncronas `std::process::Command::new("git")` dentro de testes `#[tokio::test]` com runtime `current_thread` causam deadlock se o `post-commit` precisar se comunicar com o daemon rodando na mesma thread; usar `tokio::process::Command` assíncrono em testes integrados.
2. **Escopo `base_ref` e `octryx.toml`**: como o `octryx-checks` compara o worktree com `base_ref` (padrão `main`), `octryx.toml` precisa estar commitado na branch base antes de criar worktrees gerenciados, senão aparece em `scope_violations` de todas as tasks com escopo restrito.
3. **Permissão do Codex em `git commit` de worktrees vinculados**: avaliar na Fase 4b se o perfil ou orientação de sandbox deve documentar `-c sandbox_workspace_write.writable_roots` apontando apenas ao `git-common-dir` do worktree gerenciado temporário ou manter confirmação explícita pelo humano na TUI.
4. **Escopo ainda fora da Fase 4a (alvo da EXEC-008 / Fase 4b)**:
   - TUI (`ratatui`) com lista de tasks/sessões e tela de atenção/interação.
   - Orquestração de múltiplas tasks em paralelo por run e retomada explícita pelo humano de tasks `ESCALATED` ou `BLOCKED` com reinício de época via CLI/TUI.
   - Aguarda-se um instante curto no teste quando o `[notify]` é avaliado logo após transição terminal porque o despacho `dispatch_notification` ocorre de forma não bloqueante via `tokio::spawn`.

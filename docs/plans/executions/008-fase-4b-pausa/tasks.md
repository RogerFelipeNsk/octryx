# EXEC-008 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §13 (estados da run, gatilhos, procedimento de pausa, manifesto, retomada, `/end`), §14, D14, D25, D29; contrato em `crates/octryx-core/src/api.rs` e `crates/octryx-adapters/src/adapter.rs`; o [relatório da EXEC-007](../../../reports/fase-4a-ciclo.md).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| K1 | A run é derivada do log: eventos `runs.<run>.*` (`started`, `pausing`, `paused`, `resuming`, `resumed`, `ending`, `ended`). `run_id` = `run-<sessão lead original>`; o lead da run muda de sessão numa retomada, o `run_id` não. |
| K2 | Snapshot do worktree feito **pelo Core**, sem depender do agente (§13): índice temporário (`GIT_INDEX_FILE`), `git add -A`, `git write-tree`, `git commit-tree` e `git update-ref refs/octryx/checkpoints/<run>/<task ou sessão>/<n>`. Não altera o working tree nem a branch e não dispara hooks. |
| K3 | Pedido de handoff: o daemon entrega ao agente (mecanismo da Fase 3) a instrução para parar num ponto seguro, escrever `.octryx/handoff.md` e chamar `handoff_done`; espera até `[pause] grace_seconds`; depois encerra com `SIGTERM` no grupo e `SIGKILL` após o prazo. Sessão em `NeedsAttention` não recebe injeção: é encerrada no fim do prazo, com `handoff: null` no manifesto. |
| K4 | Retomada nunca sobrescreve: worktree diferente do checkpoint gera divergência no `RunResumeResult` e no briefing. |
| K5 | Retomada nativa quando o perfil é o mesmo e há `native_session_id` (`Adapter::resume_args`); senão, sessão nova com **briefing** (estado das tasks, handoff, mensagens pendentes, divergências). O lead pode voltar em outro harness. |
| K6 | Relógios dos guardrails de tempo param durante a pausa (`elapsed_minutes` no manifesto). |
| K7 | Queda do daemon: no reinício, runs que tinham sessões vivas viram `PAUSED` com `reason: daemon_crash` e `clean: false`, com manifesto reconstruído do log. |

---

## Trilha A — daemon (worker `agy-a`)

Caminhos permitidos: `crates/octryxd/**`, `crates/octryx-bus/**`, `crates/octryx-pty/**`, `crates/octryx-checks/**`.

### TASK-A1 — Runs e pausa graciosa

- Registro de runs (K1), `run.list` e `run.get`.
- `run.pause` (por `run_id` na Control API e por token do lead via `pause_run`) e o gatilho "lead encerrado" (`lead_exited`: pausa graciosa dos workers, lead sem handoff). Procedimento §13 com K2, K3 e K6: `pausing`, para de despachar e de entregar o que não é essencial, cancela checks em andamento (voltam a rodar na retomada), revisão em andamento termina no prazo ou é descartada, handoffs, snapshots, ids nativos, encerramento, manifesto em `<data_dir>/runs/<run>/manifest.json` e no evento `runs.<run>.paused`.
- `agent.handoff_done`.

**Critérios de aceite**

1. Teste com harness falso (lead e worker no meio de uma rodada, com arquivo novo e arquivo modificado no worktree): depois da pausa, o ref de checkpoint contém as duas mudanças, a branch e o working tree estão intactos, as sessões terminaram sem órfãos e o manifesto está completo.
2. Sessão em `NeedsAttention` não recebe injeção e entra no manifesto com `handoff: null`.
3. Lead encerrado → pausa graciosa dos workers com `reason: lead_exited`.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-A2 — Retomada e `/end`

- `run.resume` (K4, K5): confere cada worktree contra o checkpoint, sobe o lead (perfil pedido ou o do manifesto) e os workers no mesmo worktree, com retomada nativa ou briefing, reentrega o inbox, executa de novo checks e revisões cancelados, retoma os relógios (K6), publica `resumed`.
- `run.end`: handoff, encerramento, resumo final com métricas por task e sessão (D25), `ended`; refs de checkpoint removidos salvo `keep_checkpoints`.

**Critérios de aceite**

1. Teste: pausa no meio da rodada → retomada → worktree intacto, mensagem pendente reentregue, o worker entrega e o ciclo continua até `APPROVED` (revisor falso).
2. Retomada com outro perfil de lead usa briefing (sem `resume_args`); com o mesmo perfil e id nativo, usa `resume_args`.
3. Divergência (arquivo alterado no worktree durante a pausa) aparece no resultado e no briefing, e nada é sobrescrito.
4. `run.end` com e sem `keep_checkpoints`.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-A3 — Recuperação de queda

- K7 no reinício do daemon, reaproveitando o `daemon_restart` da EXEC-004.
- A run recuperada pode ser retomada como qualquer outra.

**Critérios de aceite**

1. Teste: daemon com run ativa recebe `kill -9`; no reinício, a run está `PAUSED` (`daemon_crash`, `clean: false`) com manifesto coerente; `run.resume` funciona.
2. Nenhum órfão depois da queda e da retomada.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

---

## Trilha B — adapters, CLI e MCP (worker `grok-b`)

Caminhos permitidos: `crates/octryx-adapters/**`, `crates/octryx-cli/**`.

### TASK-B1 — Retomada nativa, comandos e sandbox do Codex

- `resume_args` no Claude Code (`--resume <id>`), Codex (retomada por id; conferir no `--help` da versão instalada a forma correta, subcomando ou flag) e `agy` (`--conversation <id>`).
- Slash commands `/pause` e `/end` (lead) nos três harnesses, levando às tools `pause_run` e `end_run`.
- Pendência da EXEC-007: em `managed_worktree`, o sandbox `workspace-write` do Codex inclui o diretório git comum como raiz gravável, para o worker commitar sem pedido de confirmação.

**Critérios de aceite**

1. Testes dos planos.
2. **Teste real** (permissões normais) de retomada nativa em cada harness: uma conversa mínima é iniciada, o id nativo é capturado e a retomada mostra o contexto anterior. Documentar sanitizado.
3. **Teste real:** Codex num worktree gerenciado faz `git commit` sem diálogo de confirmação.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B2 — CLI, launcher e MCP da pausa

- MCP: `pause_run` (`run.pause` com o token), `end_run` (`run.end` com o `run_id` da convenção, a partir de `agent.whoami`) e `handoff_done`.
- CLI: `octryx runs [--all]`, `octryx pause [<run>]`, `octryx end <run>`; launcher `octryx <perfil> --resume [<run>]` (sem `run`: a run pausada mais recente do diretório atual; várias ambíguas → lista e pede o id) que chama `run.resume` e faz `attach` na nova sessão do lead.
- `Ctrl-] p` no launcher pausa a run.

**Critérios de aceite**

1. Testes contra um daemon falso: cada comando chama o método certo; `--resume` sem run escolhe a mais recente e recusa ambiguidade.
2. `Ctrl-] p` envia `run.pause` (teste da máquina do prefixo).

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## Pool

### TASK-C1 — Ponta a ponta da Fase 4b

**Depende de:** todas as tarefas das trilhas. Merge da outra trilha só no seu worktree, numa branch `exec/008-<x>-c1`.

- **Determinísticos:** pausa no meio da rodada e retomada sem perda (worktree e inbox); `kill -9` no daemon durante a run → recuperação → retomada; `/end` com e sem `keep_checkpoints`.
- **Real** (`#[ignore]`, executado e registrado): Claude Code lead cria a task e sobe um worker Codex; no meio da rodada, `run.pause`; retomada com o lead em **outro harness** (`agy` ou Codex) por briefing e o worker retomado; o ciclo continua até um estado final. Até 3 tentativas registradas.
- `shasum` das configs globais antes e depois: iguais.

**Caminhos permitidos:** `crates/octryx-cli/tests/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-C2 — Relatório da EXEC-008

`docs/reports/fase-4b-pausa.md`: o que foi construído, como usar (`/pause`, `Ctrl-] p`, `octryx runs`, `--resume`, `/end`), critério de saída com evidência, comportamento real, limitações e o que falta para a v1.

**Caminhos permitidos:** `docs/reports/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

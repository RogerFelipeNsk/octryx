# EXEC-009 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §10, §12, §15, D17, D26, D29; o contrato em `crates/octryx-core/src/{api,config}.rs`; o [relatório da EXEC-008](../../../reports/fase-4b-pausa.md).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| L1 | **Identificação do processo que chama (D30).** Em cada conexão, o daemon lê o PID e o UID do processo do outro lado do socket. UID diferente do daemon: conexão recusada. O processo está **dentro de uma sessão** quando `getsid(pid)` é o PID raiz de uma sessão viva, ou quando algum ancestral dele é esse PID (subindo a cadeia de `ppid`, até 64 níveis, com `ps -o ppid= -p` e timeout). Fora disso, é o humano. |
| L2 | **Classes de método** (`MethodClass`). `Public`: `system.ping`. `Agent`: exige token e a identidade vem dele (`agent.*`, `msg.*`, `inbox.*`, `events.wait`, `task.signal`, `hook.report`, `run.pause` com `token`, `run.end` com `token`). `HumanRead`: `task.get`, `events.list`, `session.list`/`get`/`metrics`, `run.list`/`get`, `approval.list`. `HumanAction`: o resto (`task.create`/`assign`/`cancel`, `session.spawn`/`kill`/`attach`, `run.pause`/`run.end` com `run_id`, `run.resume`, `system.stop_all`, `approval.decide`). Chamada `HumanAction` de dentro de uma sessão → `ERR_FORBIDDEN`, com evento de auditoria `security.<sessão>.forbidden`. Método novo sem classe: o teste falha (lista exaustiva). |
| L3 | **Fila de aprovação.** Quando a decisão de `hook.report` é `ask`, o daemon abre um `ApprovalRequest` (`approvals.<id>.requested` + notificação) e **segura a resposta** do hook até `approval.decide` ou até `approval_timeout_seconds`. Aprovado → `allow`; negado → `deny` com a nota; tempo esgotado → `deny` (`approvals.<id>.expired`). Pausa, fim da run ou fim da sessão negam os pedidos pendentes dela. |
| L4 | **Guarda de git.** Workers em worktree gerenciado recebem `OCTRYX_ALLOWED_REF=refs/heads/octryx/<sessão>`. O daemon instala um hook `reference-transaction` no diretório de hooks do repositório, com marcador e encadeamento como o `post-commit` (D17, J2). **Sem a variável, o hook não faz nada** (o humano e o checkpoint do daemon não são afetados); com ela, recusa na fase `prepared` qualquer ref `refs/*` diferente da permitida. Pseudo-refs fora de `refs/` (`HEAD`, `ORIG_HEAD`…) passam. |

---

## Trilha A — daemon (worker `agy-a`)

Caminhos permitidos: `crates/octryxd/**`, `crates/octryx-bus/**`, `crates/octryx-pty/**`, `crates/octryx-checks/**`.

### TASK-A1 — Identificação do processo que chama e classes de método

- L1 e L2 no servidor da Control API. `run.end` passa a usar `RunEndParams`: o humano manda `run_id`, e com `token` a run é a do lead dono do token.
- Uma função `method_class(&str) -> Option<MethodClass>` cobrindo todos os métodos do dispatcher, e um teste que falha se algum método não tiver classe.

**Critérios de aceite**

1. Teste com harness falso: um script dentro da sessão chama `task.cancel`, `session.kill`, `session.attach`, `system.stop_all`, `run.resume` e `approval.decide` sem token → `ERR_FORBIDDEN`, um evento de auditoria por chamada e nenhum efeito.
2. O mesmo script consegue as leituras (`task.get`, `run.list`) e os métodos de agente com o próprio token.
3. O script faz `setsid` (ex.: `python3 -c 'import os; os.setsid(); ...'`) e continua sendo reconhecido pela cadeia de ancestrais.
4. O teste do processo de teste (fora de sessão) continua com acesso total: os testes existentes passam.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-A2 — Fila de aprovação humana

- L3 no daemon, `approval.list` e `approval.decide`; notificação com `[notify] on` incluindo `approval.requested`.

**Critérios de aceite**

1. Teste: comando que casa um padrão `ask` → pedido pendente em `approval.list` → `approve` → o hook responde `allow`; outro → `deny` com a nota; outro → expira (timeout curto no teste) em `deny`.
2. Pausar a run com pedido pendente → o pedido é negado e some da lista.
3. A espera não bloqueia outras chamadas do daemon (teste com duas conexões).

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A3 — Guarda de git e pendências da EXEC-008

- L4: `OCTRYX_ALLOWED_REF` no spawn de workers em worktree gerenciado e o hook `reference-transaction` com marcador, encadeamento e remoção na limpeza.
- O evento `runs.<run>.paused` sai com o horário do fim da pausa.
- Investigar e corrigir a intermitência de `guardrails_round_timeout_and_total_time_with_injectable_clock_and_timer` sob carga (falhou 1 vez em 4 rodadas completas).

**Critérios de aceite**

1. Teste num repositório temporário: com a variável, `git branch -f main HEAD` e `git update-ref refs/heads/main HEAD` falham, e o commit na própria branch passa; sem a variável, tudo passa; o checkpoint da pausa continua funcionando.
2. Hook existente é encadeado, nunca sobrescrito.
3. Teste do horário do evento `paused`.
4. A suíte completa passa 3 vezes seguidas (`cargo test --workspace`), anotado no `worker_notes`.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## Trilha B — adapters, CLI, launcher e README (worker `grok-b`)

Caminhos permitidos: `crates/octryx-adapters/**`, `crates/octryx-cli/**`, `README.md`.

### TASK-B1 — Aprovações, atalhos e `end_run`

- CLI: `octryx approvals` (lista), `octryx approve <id> [--note]`, `octryx deny <id> [--note]`.
- Launcher (máquina do prefixo `Ctrl-]`):
  - `Ctrl-] a`: mostra o pedido pendente mais antigo e lê `y`/`n`;
  - `Ctrl-] e`: mostra os últimos 30 eventos da run, e qualquer tecla volta;
  - `Ctrl-] t`: lista as sessões da run, escolhe uma pelo número e faz attach nela; `Ctrl-] t` de novo volta ao lead.
  O terminal é restaurado na volta; a sessão do lead não é afetada.
- Tool `end_run` do MCP: passa a chamar `run.end` com o `token` (sem `run.list`).
- Hooks de pré-execução (Claude e `agy`, onde houver): timeout do hook ≥ `approval_timeout_seconds + 15`, para a espera da fila não estourar.

**Critérios de aceite**

1. Testes contra um daemon falso: cada comando chama o método certo; `end_run` manda `token`.
2. Testes da máquina do prefixo para `a`, `e` e `t` (sem terminal real).
3. Teste dos planos com o timeout do hook.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B2 — README da v1

Reescrever o `README.md` (em inglês), mantendo o tom e as imagens de `assets/`, com o que **existe de fato**: instalação a partir do código-fonte, `octryx init`, `octryx claude` / `shell-init` (`claude --octryx`), `/dispatch`, o ciclo (commit → checks → revisão → aprovado/ajustes), pausa/retomada/fim, atalhos `Ctrl-]`, política de comandos e aprovações, `octryx runs`/`task show`/`events`, modelo de segurança (o que o Octryx garante e o que não garante) e status por fase. Sem dados pessoais; caminhos de exemplo com `example`.

**Critérios de aceite:** cada comando citado existe no `--help` do binário (conferir e listar no `worker_notes`); `scripts/check-sensitive.sh` limpo.

**Limites:** `max_rounds: 3`, tempo sugerido 40 min.

---

## Pool

### TASK-C1 — Ponta a ponta da EXEC-009 (determinístico)

**Depende de:** todas as tarefas das trilhas. Merge da outra trilha só no seu worktree, numa branch `exec/009-<x>-c1`.

- Com harness falso e o binário `octryx` real: um agente falso tenta `octryx task cancel`, `octryx stop --all` e `octryx attach` → recusado; `octryx approve` pelo processo de teste libera um comando `ask` do agente; o worker falso não consegue `git branch -f main`.
- **Sem harness real** (a validação real é do lead).

**Caminhos permitidos:** `crates/octryx-cli/tests/**`. **Limites:** `max_rounds: 3`, tempo sugerido 45 min.

### TASK-C2 — Relatório e arquitetura

`docs/reports/v1-fechamento.md` (o que foi feito, o modelo de segurança e os limites dele, como usar as aprovações e os atalhos) e, em `docs/architecture.md`, a D30 (identificação do processo que chama) na §20 e a §15 atualizada.

**Caminhos permitidos:** `docs/reports/**`, `docs/architecture.md`. **Limites:** `max_rounds: 3`, tempo sugerido 30 min.

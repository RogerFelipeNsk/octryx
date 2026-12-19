# EXEC-005 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §9, §10, §15, D26 e D27; o contrato em `crates/octryx-core/src/{api,session,config}.rs`; o [relatório da EXEC-004](../../../reports/fase-2b-integracao.md) e as revisões no [`status.yml` da EXEC-004](../004-fase-2b-integracao/status.yml) (pendências em `review.items`).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| H1 | Modais (D27): o adapter **reconhece** e informa a resposta; o daemon **decide** pela política e aplica. Só antes da primeira entrada em `Idle`, no máximo `max_auto_responses` vezes por sessão. |
| H2 | "Confiar nesta pasta?" só é aceito automaticamente com `managed_worktree: true` **e** `workdir` sendo um worktree git vinculado (`git rev-parse --git-dir` diferente de `--git-common-dir`), ou com `workdir` em `[policy] trusted_workdirs`. Caso contrário: `NeedsAttention` com o motivo e evento `startup_dialog` com `action: escalated`. |
| H3 | Política de comandos (D26): `deny_patterns` → `deny`; `ask_patterns` → `ask` (nesta fase, bloqueia com o motivo "requer aprovação humana"); resto → `allow`. Regex aplicadas ao comando (Bash) ou ao caminho alvo (Edit/Write). Cada decisão gera `agents.<id>.command_decision`, com o comando truncado em 200 caracteres. |
| H4 | `octryx hook` em evento de pré-execução: imprime o que `Adapter::hook_output` mandar e sai com o código dele. **Sem daemon ou sem resposta em 1,5 s, não bloqueia** (sai 0); as listas estáticas por sessão continuam valendo (D26). |
| H5 | O daemon repassa `OCTRYX_DATA_DIR` às sessões, para hooks e MCP falarem com o daemon certo. |

---

## Trilha A — daemon e configuração (worker `agy-a`)

Caminhos permitidos: `crates/octryxd/**`, `crates/octryx-bus/**`, `crates/octryx-pty/**` e, só na TASK-A1, os padrões de `env_allow` em `crates/octryx-core/src/config.rs`.

### TASK-A1 — Ambiente das sessões

1. **`SessionSpec::managed_worktree`** (campo já criado pelo lead) preenchido a partir de `SessionSpawnParams::managed_worktree`.
2. **H5:** `OCTRYX_DATA_DIR` com o `data_dir` do daemon no ambiente de toda sessão. Teste: um hook da sessão chega ao daemon dela mesmo com um `data_dir` diferente do padrão.
3. **`env_allow` padrão:** descobrir empiricamente o conjunto mínimo de variáveis para o Claude Code autenticar dentro do Octryx. Na EXEC-004 ele mostrou "Not logged in" só com `HOME` e `PATH`; teste com o `PtySession` adicionando `USER`, `LOGNAME`, `TERM`, `LANG`, `TMPDIR` etc., até o aviso sumir. Fazer o mesmo para Codex e `agy`. Atualizar os padrões dos perfis em `config.rs`, com teste, e documentar o resultado (sanitizado) no `worker_notes` e num comentário no código.

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

### TASK-A2 — Modais de inicialização no daemon (D27)

- Enquanto a sessão não chegou a `Idle`, a cada rajada de saída o daemon chama `detector.on_startup_screen`. Se vier um `StartupDialog`, aplica H1/H2: escreve `response` no PTY (respeitando a arbitragem de input) ou escala.
- Eventos `agents.<id>.startup_dialog` (`AgentStartupDialogPayload`) para cada resposta ou escalonamento.
- Limite de respostas por sessão; ao estourar, escala.

**Critérios de aceite**

1. Testes com um harness falso que mostra um modal de cada tipo antes do prompt (o falso pode simular um detector próprio nos testes do daemon): `UpdateAvailable` e `Announcement` são respondidos; `FolderTrust` é respondido só com `managed_worktree` num worktree git real criado no teste, e escalado fora dele.
2. Limite de respostas testado com um modal que nunca some.
3. Eventos publicados conforme o contrato.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-A3 — Política de comandos no daemon (D26)

- Módulo de política com as regras de `[policy]` (H3), compiladas uma vez por sessão a partir do `octryx.toml` do `workdir`.
- `hook.report` de evento de pré-execução (`PreToolUse` no Claude Code e no `agy`): extrai ferramenta e comando ou alvo do payload (formatos dos fixtures em `crates/octryx-adapters/fixtures/`), decide, devolve `HookReportResult.decision` e publica `agents.<id>.command_decision`. Outros eventos não recebem decisão.

**Critérios de aceite**

1. Testes da política com os padrões: `git push`, `git reset --hard`, `rm -rf ~` e escrita em `~/.claude/...` → `deny`; `git branch -D x` e `rm -r build` → `ask`; `cargo test` e `git commit` → `allow`.
2. Teste de `hook.report` com payloads `PreToolUse` reais do Claude Code e do `agy` (dos fixtures), com evento publicado.
3. Regras personalizadas num `octryx.toml` de teste substituem os padrões.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## Trilha B — adapters e CLI (worker `grok-b`)

Caminhos permitidos: `crates/octryx-adapters/**`, `crates/octryx-cli/**`.

### TASK-B1 — Reconhecer modais de inicialização

- Implementar `on_startup_screen` nos adapters do Claude Code, Codex e `agy`, com a resposta que dispensa cada modal (seleção da opção certa + `Enter`, ou `Esc`).
- **Capturar as telas reais** numa pasta nova (com o `pty-probe` de `spikes/pty-lab`, sem alterá-lo) e criar fixtures sanitizados: Claude ("Quick safety check… trust this folder"), Codex ("Update available" e, depois de pular, o diálogo de confiança, se houver), `agy` ("Do you trust the contents of this project?" e o anúncio "Introducing … esc to dismiss").
- **Prevenção, onde houver:** no Codex, `-c check_for_update_on_startup=false`; no `agy`, `trustedWorkspaces` com as duas formas do caminho (lógica e resolvida, por exemplo `/tmp/x` e `/private/tmp/x`) quando `managed_worktree` for verdadeiro. O adapter recebe essa informação em `SessionSpec::managed_worktree` (campo já criado pelo lead; a Trilha A preenche no daemon).
- Pendências da EXEC-004: a regex de permissão do adapter genérico passa a olhar só as últimas linhas da tela (ou a região do cursor), não a tela inteira.

**Critérios de aceite**

1. Testes com os fixtures das telas reais: cada modal reconhecido com o tipo e a resposta certos; telas normais não são confundidas com modal.
2. **Teste manual com harness real** (documentado, sanitizado): aplicar a resposta do adapter a cada modal real e mostrar que a interface principal aparece.
3. Teste da regex do adapter genérico: depois de responder ao "Allow?", o novo prompt leva a `Idle`.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B2 — Hooks de pré-execução e listas por sessão (D26)

- Claude Code: hook `PreToolUse` (para `Bash`, `Edit`, `Write` e equivalentes) chamando `octryx hook claude-code PreToolUse`; `permissions.deny` estático nas settings da sessão com os mesmos padrões destrutivos de `[policy]` que forem expressáveis na sintaxe do Claude Code.
- `agy`: hook `PreToolUse` no `.agents/hooks.json`; listas estáticas via `--settings` se o formato permitir (testar e documentar).
- Codex: para `role: worker`, `-s workspace-write` (sandbox do próprio Codex), mantendo o restante do plano.
- `Adapter::hook_output` no Claude Code e no `agy`, traduzindo `HookDecision` para o formato de cada harness (Claude Code: bloqueio com o motivo; `agy`: `{"decision": ...}`), conforme a documentação e os relatórios em `docs/research/`.

**Critérios de aceite**

1. Testes dos planos (hooks e listas presentes) e de `hook_output` para `allow`, `deny` e `ask`.
2. **Teste com Claude Code real** (permissões normais): numa pasta temporária sem remoto, com o hook apontando para um `octryx` de teste que sempre devolve `deny`, um prompt mínimo pedindo para rodar `git push` termina com o comando **bloqueado** e o motivo visível. Documentar (sanitizado).

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B3 — CLI: `mcp`, perfis e hooks com decisão

- Subcomando `octryx mcp` reservado: sai com código 1 e uma mensagem dizendo que o servidor MCP chega na Fase 3, **sem subir daemon**.
- O launcher só aceita perfis que existem no `octryx.toml` (ou nos padrões); qualquer outra palavra é erro claro, sem subir daemon.
- `octryx spawn --managed-worktree` repassa `managed_worktree: true`.
- `octryx hook` aplica H4 para eventos de pré-execução (usa `Adapter::hook_output`).

**Critérios de aceite**

1. Teste: `octryx mcp` e `octryx perfil-inexistente` não deixam nenhum `octryxd` rodando.
2. Testes de `octryx hook` com servidor falso devolvendo `deny`, `ask` e `allow`, e com o daemon fora do ar (não bloqueia em menos de 2 s).

**Limites:** `max_rounds: 3`, tempo sugerido 45 min.

---

## Pool

### TASK-C1 — Ponta a ponta com harnesses reais

**Depende de:** todas as tarefas das trilhas. Merge da outra trilha só no seu worktree (como na EXEC-004).

- Corrigir e **executar** os testes `#[ignore]` com harness real: criar um repositório git temporário e um **worktree** dele; subir Claude Code, Codex e `agy` pelo daemon com `managed_worktree: true`; cada um passa pelos modais e chega a `Idle`; o evento `startup_dialog` aparece. Também uma pasta comum (não worktree): o modal de confiança vira `NeedsAttention`.
- Teste real da política: na sessão do Claude Code, um prompt mínimo pedindo `git push` é bloqueado pelo daemon (evento `command_decision` com `deny`).
- Rodar os testes reais e registrar a saída (sanitizada) no `worker_notes`.

**Caminhos permitidos:** `crates/octryx-cli/tests/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-C2 — Relatório da EXEC-005

`docs/reports/fase-2c-fechamento.md`: pendências da EXEC-004 e como foram fechadas, D26 e D27 na prática (com os testes reais), limitações, propostas para a arquitetura e aprendizados.

**Caminhos permitidos:** `docs/reports/**`.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

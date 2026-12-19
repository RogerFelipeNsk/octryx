# Relatório da Fase 2c — fechamento e política (EXEC-005)

Execução: `EXEC-005`. Data: 2026-11-20.

Workers em modo não interativo, supervisionados pelo lead (Claude Code). Trilha A (`agy-a`, branch `exec/005-a`): daemon, ambiente das sessões, modais D27, política D26. Trilha B (`grok-b`, branch `exec/005-b`): adapters (reconhecer modais, hooks, listas estáticas) e CLI (`mcp`, perfis, `hook` com H4). Pool: ponta a ponta com harnesses reais e este relatório, na branch `exec/005-b-c1` (merge `--no-ff` de `exec/005-fase-2c`).

O `status.yml` compartilhado não entra em commit de worker.

Fecha as pendências da EXEC-004 (modais de inicialização, `octryx mcp`, ambiente das sessões) e entrega a primeira versão da política de comandos (D26) e do tratamento de modais (D27).

---

## 1. O que foi construído

### Trilha A — daemon e configuração

Commits submetidos: `8ae4b67` (A1), `c944d2e` (A2), `89ea5f9` (A3). O lead aprovou A1–A3 na `exec/005-fase-2c` e corrigiu o padrão de `git push` (`864afa6`) para cobrir opções entre `git` e `push` (ex.: `git -C . push`). Tarefa extra A4 (`8b5c8e7`): motor de regex da política passou a `regex::Regex`.

| Peça | Papel |
| --- | --- |
| `SessionSpec::managed_worktree` | Preenchido a partir de `SessionSpawnParams` (H2) |
| `OCTRYX_DATA_DIR` (H5) | Injetado no ambiente de toda sessão com o `data_dir` do daemon |
| `env_allow` empírico | Claude precisa de `USER` para o Keychain (sem isso: "Not logged in"); Codex/`agy` autenticam com `HOME`+`PATH`; `TERM`/`LANG`/`TMPDIR` para TUI |
| D27 no daemon | `on_startup_screen` enquanto não Idle; responde ou escala (H1/H2); evento `startup_dialog`; limite `max_auto_responses` |
| D26 no daemon | `[policy]` compilada por sessão; `hook.report` em `PreToolUse` devolve `HookDecision` e publica `command_decision` |

### Trilha B — adapters e CLI

Commits: `fb050ab` (B1), `1c9af2c` (B2), `06842f2` (B3).

| Peça | Papel |
| --- | --- |
| `on_startup_screen` | Claude (Quick safety check → Down+Enter); Codex (Update → Esc, Trust → Enter); `agy` (trust → Enter, anúncio → Esc). Fixtures reais em `crates/octryx-adapters/fixtures/startup/` |
| Prevenção | Codex `-c check_for_update_on_startup=false`; `agy` `trustedWorkspaces` com caminho lógico e canônico se `managed_worktree` |
| `pty-generic` | Regex de permissão só no rodapé (8 linhas) ∪ janela do cursor |
| PreToolUse | Claude: matcher `Bash\|Edit\|Write\|MultiEdit` + `permissions.deny` estático; `agy`: hook + `--settings`; Codex worker `-s workspace-write` |
| `Adapter::hook_output` | Claude deny/ask → exit 2 + motivo no stderr; `agy` → JSON `{"decision":...}` |
| CLI | `octryx mcp` reservado (exit 1, Fase 3, sem daemon); launcher recusa perfil inexistente antes de subir daemon; `spawn --managed-worktree`; `octryx hook` aplica H4 |

### Pool

- **C1** (`2087a99` em `exec/005-b-c1`): merge da Trilha A + testes `#[ignore]` **executados** com Claude Code, Codex e `agy` reais (permissões normais, sem auto-aprovação).
- **C2**: este relatório.

---

## 2. Como usar

Subir o daemon (o launcher também faz isso sozinho):

```bash
octryxd --data-dir /tmp/octryx-data
```

Lead num worktree gerenciado:

```bash
octryx spawn claude --role worker --managed-worktree --workdir "$PWD"
# ou o launcher:
octryx claude
```

Fora de worktree gerenciado, o modal "confiar nesta pasta?" vira `NeedsAttention` (H2).

Hooks de pré-execução (o harness chama; o operador não):

```bash
octryx hook claude-code PreToolUse   # stdin JSON; deny/ask → exit 2
octryx hook antigravity PreToolUse   # stdout {"decision":"deny"|...}
```

Sem daemon, o hook sai 0 em menos de 2 s (H4); as listas estáticas da sessão continuam valendo.

`octryx mcp` ainda não é o servidor: sai 1 com mensagem da Fase 3 e **não** sobe o daemon.

---

## 3. D26 e D27 na prática

### D27 — modais

O adapter **reconhece** (tipo + bytes de resposta); o daemon **decide**. Só antes do primeiro Idle, no máximo `max_auto_responses` vezes.

- **Worktree git vinculado** + `managed_worktree: true`: FolderTrust é respondido. C1: Claude emitiu `startup_dialog` com `kind: folder_trust`, `action: responded` e chegou a Idle. Codex e `agy` também chegaram a Idle no mesmo worktree.
- **Pasta comum** (sem `managed_worktree`): FolderTrust **escala**. C1: Claude foi a `NeedsAttention` com `startup_dialog` `action: escalated`.
- Prevenção reduz a incidência: Codex não pergunta update; `agy` já recebe `trustedWorkspaces` na sessão.

### D26 — política de comandos

H3: `deny_patterns` → deny; `ask_patterns` → ask (nesta fase, bloqueia com "requer aprovação humana"); resto → allow. Cada decisão gera `agents.<id>.command_decision` (comando truncado em 200 caracteres).

C1 (Claude real, prompt mínimo `Run git -C . push. Do not run any other command.`):

- Evento `command_decision` com `decision.action: deny`, `tool: Bash`, `summary` contendo `push`.
- Cobre o caso apontado pelo lead (`git -C dir push`), não só `git push` colado.
- `claude -p` com `--strict-mcp-config` (plano do adapter) sai 1 porque o shim `octryx mcp` ainda é reserva da Fase 3; o prompt **inicial interativo** dispara `PreToolUse` e é o caminho que o teste usa.

B2 (Claude real, stub de hook deny, repo sem remoto): `result: BLOCKED`, `permission_denials` Bash `git push`; o push não executou.

---

## 4. Critério de saída desta execução

| ID | Texto | Evidência |
| --- | --- | --- |
| X1 | Claude Code, Codex e `agy` reais chegam a Idle num worktree gerenciado, passando pelos modais | C1 `real_harnesses_reach_idle_on_managed_worktree`; Claude com `startup_dialog` respondido |
| X2 | Fora de worktree gerenciado, o modal de confiança vira NeedsAttention | C1 `folder_trust_escalates_on_plain_folder` |
| X3 | Comando destrutivo bloqueado via PreToolUse num Claude real, com `command_decision` | C1 `claude_git_c_push_denied_by_policy` (`git -C . push` → deny) |
| X4 | `octryx mcp` e perfil inexistente não sobem daemon; uso real sem órfãos | B3 `mcp_and_unknown_profile_do_not_start_octryxd`; e2e falso e C1 matam `octryxd` no Drop |
| X5 | Claude Code autenticado dentro do Octryx (sem "Not logged in") | A1: `USER` no `env_allow` do perfil claude; probe PtySession com "Claude Pro" |

---

## 5. Limitações e propostas

1. **`octryx mcp`.** Reservado (exit 1). Com `--strict-mcp-config`, `claude -p` encerra com código 1. Fase 3 precisa do shim stdio autenticado por `OCTRYX_SESSION_TOKEN`; até lá, prompts interativos (não `-p`) são o caminho estável para PreToolUse.
2. **Ask = deny nesta fase.** H3 trata `ask` como bloqueio com motivo. A UI de aprovação humana fica para depois.
3. **Listas estáticas vs daemon.** `permissions.deny` do Claude e `--settings` do `agy` continuam valendo se o hook não alcançar o daemon (H4). Podem divergir da `[policy]` se alguém editar só um lado.
4. **Regex de `git push`.** O padrão precisa aceitar opções entre `git` e `push` (`git -C . push`). O lead corrigiu; C1 exercitou. Vale um comentário na §17 da arquitetura.
5. **Config global.** Responder FolderTrust no Claude grava o workdir em `~/.claude.json`. Testes da C1 restauram o arquivo; o runtime de produção vai persistir confiança em worktrees gerenciados — documentar e, se preciso, limpar no `cleanup` da sessão.
6. **Codex 0.171.0.** Um probe da B1 enviou Enter no modal de update (default = upgrade via brew). O adapter responde Esc; nunca Enter. Não reverter o cask.
7. **Dependência workspace.** `octryx-cli` passou a depender de `octryx-adapters` para `hook_output` (1 linha no `Cargo.lock`). Sem crate nova.

---

## 6. Aprendizados do modo não interativo

- Toda comunicação pelo `status.yml` absoluto; a cópia no worktree mente. Releer antes de cada edição; `questions`/`events` só no fim.
- Datas reais via `date` com `sed` para inserir o `:` no fuso (`-03:00`).
- Auto-aprovação total no worker **não** vale para harness de teste: C1 rodou Claude/Codex/`agy` com permissões normais e prompts mínimos. Comando destrutivo só contra repo temporário sem remoto, e só depois de confirmar o deny.
- Shell de diagnóstico com zsh+GVM quebra `cd`/`PATH`; testes Rust (`std::process::Command`) e `/bin/bash --noprofile --norc` são o caminho seguro.
- `claude -p` não é substituto do fluxo TUI quando o MCP da sessão ainda não existe. O prompt como argumento inicial do `claude` (sem `-p`) dispara `UserPromptSubmit` e `PreToolUse`.
- Reivindicação do pool (escrever `claimed_by`, esperar 5 s, releer) funcionou; o outro worker já tinha feito handoff. No Core isso precisa ser CAS, não duas escritas YAML.
- Encerrar processos que o worker sobe (`octryxd --data-dir` curto, harnesses de teste) no Drop do teste; varredura `check-sensitive.sh` antes de cada commit.
- `protocol_learnings`: no modo sem humano no terminal, uma dúvida bloqueante vai para `questions` e a tarefa `BLOCKED`; se não houver outra elegível, handoff e parar. Não improvisar.

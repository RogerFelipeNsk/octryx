# EXEC-016 — Tarefas

## Contexto (medido pelo lead em 2026-12-19)

- **vultus.** O worker Kiro ficou 45 min em builds Android/Gradle sem commitar e a task foi `BLOCKED` por `round_timeout` (`[guardrails] max_minutes = 45`); o trabalho ficou no worktree, sem aviso prévio a ninguém. Watchdog em `crates/octryxd/src/sessions.rs` (laço com `evaluate_in_progress_time`; prazo da rodada, de inatividade e total).
- **Mensagens do runtime.** `SessionService::notify_lead_task_outcome` (sessions.rs) publica `msgs.<lead>` com `source = core`; o PTY recebe `[octryx] Instrução do runtime Octryx: …` quando ocioso. Orientação de papel em `crates/octryx-adapters/src/commands.rs` (`LEAD_BRIEFING`, `WORKER_BRIEFING`).
- **Launcher.** `crates/octryx-cli/src/launcher.rs`: `take_resume_flag` e o bloco `if resume` (`RunId::new(id)` direto). Os avisos `env[...] fica vazio no plano` vêm de `warnings` em `claude.rs`, `codex.rs` e `antigravity.rs`, impressos por `launcher.rs` (`aviso: …`).
- **Kiro 3.13.0.** O runtime usa `includeMcpJson: false` nos próprios agentes internos; sem isso o agente da sessão carrega o `mcp.json` global (no vultus apareceu "metabase requires OAuth").
- **Codex 0.179.0 e hooks** (medido com `codex exec` real, repositório temporário):
  - `-c 'hooks.PreToolUse=[{matcher="",hooks=[{type="command",command="<script>"}]}]'` sozinho é ignorado (hook sem confiança persistida).
  - Com `--dangerously-bypass-hook-trust` o hook roda; saída 2 com motivo no stderr bloqueia o comando ("Command blocked by PreToolUse hook: <motivo>").
  - Entrada no stdin no formato do Claude: `{"session_id","turn_id","cwd","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"…"},"tool_use_id",…}`.
  - A flag vale para todos os hooks habilitados, inclusive hooks de projeto (`.codex/hooks.json` ou `[hooks]` em `.codex/config.toml` no repositório) ainda não revisados.

## TASK-U1 — Aviso antes do tempo da rodada e orientação do worker

- No watchdog, quando faltar `min(10 min, 20% do limite)` para o primeiro prazo que vai vencer (rodada, inatividade ou total), publicar **uma vez por rodada** uma mensagem do runtime ao worker: "faltam N min para o limite da rodada (guardrail X): commite o progresso agora; se precisar de mais tempo, avise o lead" e outra ao lead da run ("task T: worker W perto do limite …; o humano pode aumentar `[guardrails] max_minutes`"). Reaproveite o caminho de `notify_lead_task_outcome` (generalize se precisar). Pausa da run conta como hoje.
- `WORKER_BRIEFING`: durante o trabalho, rode o teste mais estreito que cobre a mudança; a suíte completa e builds longos, uma vez antes de entregar; commite o progresso a cada etapa (cada commit roda os checks). `LEAD_BRIEFING`: aviso de limite chega como mensagem do runtime; repasse ao humano se o trabalho precisar de mais tempo.
- Testes: aviso publicado uma vez antes do bloqueio, com `set_round_timeout_override` ou relógio de teste; nenhum aviso sem task; texto das duas orientações.

## TASK-U2 — Launcher e Kiro

- `--resume <id>`: se `id` não começa com `run-`, erro antes de chamar o daemon: "'<id>' não é id de run do Octryx (run-…). Veja `octryx runs`; para retomar só a conversa do harness use o próprio harness (ex.: `claude --resume <id>`)". Run inexistente: a mensagem do daemon diz o id e sugere `octryx runs`.
- Remover dos `warnings` os avisos `env[...] fica vazio no plano` (claude, codex, agy); se o texto tiver valor de diagnóstico, mover para `debug!`.
- Kiro: `includeMcpJson: false` nos agentes da sessão (lead, worker e revisor). Teste nos testes do adapter. `KIRO_TESTED_VERSION` só muda pelo lead, depois da validação real.

## TASK-U3 — `[policy]` no Codex

- `CodexAdapter::prepare` (lead e worker): acrescentar `-c hooks.PreToolUse=[{matcher="",hooks=[{type="command",command="<octryx> hook codex PreToolUse",timeout=<segundos>}]}]` (TOML inline correto; `timeout` pelo mesmo cálculo de `pre_exec_hook_timeout_secs`) e `--dangerously-bypass-hook-trust`.
- **Guarda:** se o worktree tiver `.codex/hooks.json` ou `.codex/config.toml` com `hooks`, não acrescente nem o hook nem a flag; registre um aviso na sessão ("hooks de projeto do Codex presentes: [policy] não aplicado nesta sessão"). Se o perfil já passar `--dangerously-bypass-hook-trust` ou `hooks.` em `extra_args`, respeite e não duplique.
- Hook: `parse_hook("codex", "PreToolUse", …)` normaliza o payload do Codex (comando em `tool_input.command`; `apply_patch`, se vier, pelos caminhos como no Claude). `CodexAdapter::hook_output`: `deny` sai 2 com o motivo no stderr; `allow` e sem decisão saem 0; `ask` segue a fila de aprovação como nos outros.
- Revisor oneshot: sem hook e sem a flag (já é `read-only`).
- README (tabela de guardrails e texto do Codex) e D31/D35 sem reescrever: acrescente D38.
- Testes: plano com hook e flag (lead e worker), guarda com hooks de projeto, `extra_args` respeitado, revisor sem flag, `hook_output` (deny = 2), e teste no daemon com um `codex` falso que chama o hook gerado e confere a saída 2 para `git push origin main` (modelo: `crates/octryxd/tests/kiro_tests.rs`).

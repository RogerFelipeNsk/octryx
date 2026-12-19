# Fase 4b — Pausa, checkpoint e retomada (EXEC-008)

> Fecha a Fase 4. Agora uma run pode ser pausada a qualquer momento sem perder trabalho, retomada mais tarde (com o lead no mesmo harness ou em outro) e encerrada. Se o daemon cair, a run é recuperada a partir do log.

## O que foi construído

| Parte | Entrega |
| --- | --- |
| Runs (K1) | Estado da run derivado dos eventos `runs.<run>.*`; `run_id = run-<sessão lead original>`; `run.list`, `run.get`. |
| Pausa graciosa | Gatilhos: `run.pause` (CLI, `Ctrl-] p`, `/pause`, tool `pause_run`) e saída do lead (`lead_exited`). A pausa pede o handoff a cada agente pela injeção da Fase 3, cancela checks em andamento e encerra as sessões pelo grupo de processos. Também tira um snapshot de cada worktree via `GIT_INDEX_FILE` temporário + `commit-tree` em `refs/octryx/checkpoints/<run>/<task\|sessão>/<n>`, sem tocar no working tree nem na branch. O manifesto fica em `<data_dir>/runs/<run>/manifest.json` e no evento `runs.<run>.paused`. |
| Retomada (K4, K5) | `run.resume` compara cada worktree com o checkpoint (divergências são relatadas e nada é sobrescrito). Usa a retomada nativa quando o perfil é o mesmo e há id nativo (`claude --resume`, `codex resume`, `agy --conversation`); caso contrário, passa um briefing em `.octryx/resume-briefing.md`. Também reentrega o inbox pendente, roda de novo os checks e as revisões cancelados e desconta a pausa dos relógios dos guardrails (K6). |
| Fim | `run.end` (`octryx end`, `/end`, `end_run`): faz o handoff, encerra as sessões, publica o resumo com as métricas por sessão (D25) e remove os refs de checkpoint, salvo com `keep_checkpoints`. |
| Queda (K7) | No reinício do daemon, as runs vivas viram `PAUSED` (`daemon_crash`, `clean: false`), com o manifesto reconstruído do log; daí podem ser retomadas normalmente. |
| CLI | `octryx runs [--all]`, `octryx pause [<run>]`, `octryx end <run>`, `octryx <perfil> --resume [<run>]` (sem `<run>`, usa a pausada mais recente do diretório; se houver ambiguidade, lista as opções e pede o id) e `Ctrl-] p`. |
| Codex | Em worktree gerenciado, o sandbox `workspace-write` recebe como raízes graváveis o diretório git comum e o git-dir do worktree. Com isso o worker commita sem pedir confirmação. |

### Correções feitas pelo lead durante a validação real

O teste real revelou duas falhas que os testes com harness falso não pegavam. As duas foram corrigidas na própria EXEC-008:

1. **Worker subia sem instrução.** O lead real chama `spawn_agent` só com `task_id`, e o worker ficava parado no prompt vazio. Agora `agent.spawn` com task e sem `prompt` entrega um briefing padrão: objetivo, critérios, caminhos permitidos, checks e o pedido para entregar com um commit.
2. **A entrega não chegava ao daemon com o Codex.** Com o commit dentro do sandbox (o resultado esperado da correção acima), o hook `post-commit` também roda sandboxado e não consegue conectar ao socket. Agora, quando o worker fica `idle`, o daemon confere o worktree: se a task está `IN_PROGRESS` e há um commit novo, ainda não entregue, ele registra a entrega por conta própria. A carência é de 3 s, e o hook e a tool `submit` continuam tendo prioridade. Essa detecção vale para qualquer harness.

## Critério de saída

| # | Critério | Evidência |
| --- | --- | --- |
| X1 | Pausa no meio da rodada, retomada sem perder worktree nem inbox | `pause_mid_round_resume_cli_and_end_manages_checkpoints` (e2e) e os testes `run_pause_tests` e `run_resume_end_tests` |
| X2 | Retomada com o lead em outro harness (real) | Execução real descrita abaixo |
| X3 | Daemon morto recupera do log e a run é retomada | `sigkill_daemon_recovers_state_and_resumes_through_cli` (e2e, `kill -9` no `octryxd` real) |
| X4 | `/end` com refs conforme `keep_checkpoints` | `end_with_keep_checkpoints_true_retains_refs` e o e2e de X1; também na execução real (refs 2 → 0) |
| X5 | Codex commita sem confirmação em worktree gerenciado; configs globais intactas | `real_codex_managed_worktree_commits_without_sandbox_prompt` e execução real; SHA-256 de `~/.gemini/...settings.json` e `~/.codex/config.toml` idênticos (ver nota sobre `~/.claude.json`) |

Checks: `scripts/check.sh` verde e 256 testes, todos passando (16 ignorados, que exigem harness real). Os 4 testes reais da Trilha B foram rodados pelo lead: retomada nativa no Claude, no Codex e no `agy`, e o commit do Codex.

## Execução real (X2)

Repositório temporário com `soma(a, b)` errada e o check `cargo test --offline`. Tudo com permissões normais, sem auto-aprovação.

| t | Evento |
| --- | --- |
| 0 s | Lead **Claude Code** recebe o pedido, cria `t1` (`create_task`) e sobe um worker **Codex** (`spawn_agent`) |
| 11 s | Worker `busy`, trabalhando a partir do briefing padrão |
| 14 s | `octryx pause` com o worker no meio da rodada |
| 60 s | `PAUSED`: o lead gravou `.octryx/handoff.md`; checkpoints `…/<lead>/1` e `…/t1/1`; ids nativos capturados; nenhum processo restante. A entrega feita durante o prazo de handoff foi recusada ("run está em pausa"), como previsto. |
| 60 s | `run.resume` com `lead_profile: "agy"`: lead novo no **Antigravity** (por briefing), worker Codex retomado; `divergences: []` |
| 64 s | Worker `idle` com o commit já presente → entrega detectada → `REVIEWING` |
| 85 s | Revisor oneshot (Claude) → **`APPROVED`** |
| — | `octryx end`: `ENDED`, refs de checkpoint removidos, nenhum processo órfão |

Nota sobre `~/.claude.json`: o próprio Claude Code grava uma entrada de histórico por repositório usado. Os testes deixaram 5 entradas desse tipo, todas sem confiança aceita, o que mostra que a revogação de confiança do adapter funcionou. O lead as removeu, com cópia de segurança. Esse arquivo também muda por causa da sessão interativa do usuário, então o SHA-256 dele não serve como prova.

## Por que o teste real automatizado foi removido

O teste `#[ignore]` escrito pelo worker falhou nas 3 tentativas de cada rodada, por problemas do próprio harness de teste (espera de `idle` e confirmação de modais na tela), e consumiu cerca de 35 min em repetições. Reproduzido à mão, o fluxo funcionou na primeira vez. Ficou o registro acima no lugar do teste; um teste real estável fica para a EXEC-009.

## Limitações conhecidas

- ~~O Codex não chama `handoff_done` por conta própria: a pausa espera o `grace_seconds` inteiro (45 s na execução real).~~ **Resolvido na EXEC-010** (D31, M2): o agente que grava `.octryx/handoff.md` e fica ocioso conta como handoff feito, sem a tool. Os testes com harness falso do Codex terminam a pausa em cerca de 0,6 s com `grace_seconds = 30`; a confirmação com o Codex real é a validação V2 do lead, em [`exec-010-codex-lead.md`](exec-010-codex-lead.md). O snapshot do worktree garante o trabalho de qualquer forma.
- O evento `runs.<run>.paused` sai com o horário do início da pausa, não do fim.
- `guardrails_round_timeout_and_total_time_with_injectable_clock_and_timer` falhou 1 vez em 4 rodadas completas sob carga (intermitente).
- Os testes de exemplo geravam `octryx.toml` com `[notify]` padrão (osascript) e mostravam notificações reais no macOS durante a execução. Os testes novos devem usar `command = []`.
- Segurança da Control API: um agente rodando com o mesmo usuário do SO ainda consegue chamar o socket como humano. É o item principal da EXEC-009.

## O que falta para fechar a v1 (EXEC-009)

1. Segurança da Control API (identificação do cliente pelo processo do outro lado do socket; métodos exclusivos do humano).
2. Fila de aprovação humana para `ask`, com `Ctrl-] a`.
3. Guarda de git nos worktrees gerenciados.
4. Atalhos `Ctrl-] e` (timeline) e `Ctrl-] t` (take over).
5. Teste real automatizado estável da pausa e da retomada; correção das limitações acima.

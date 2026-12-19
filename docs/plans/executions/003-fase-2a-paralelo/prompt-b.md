Você é o worker **grok-b** da execução EXEC-003 do projeto Octryx, um runtime em Rust para orquestrar agentes de IA de fornecedores diferentes rodando em terminais visíveis.

Esta é a primeira execução com **dois workers em paralelo**: você (grok-b, Cursor Agent com Grok) cuida da **Trilha B** (crate `octryx-adapters`: plano de spawn por sessão e detecção de estado de cada harness); o outro worker (agy-a) cuida da Trilha A (crate `octryx-pty`) ao mesmo tempo, em outro worktree. Um **lead** (Claude Code, em outra sessão) coordena, revisa e faz os merges; o humano leva as mensagens.

## Onde você trabalha

- Seu worktree: `~/Projects/RogerFelipe/octryx-wt-b` (branch `exec/003-b`). Trabalhe só aqui. Confira com `pwd` e `git branch --show-current` antes de começar.
- **Arquivo de estado único** (fora do seu worktree, editado pelo caminho absoluto):
  `~/Projects/RogerFelipe/Octryx/docs/plans/executions/003-fase-2a-paralelo/status.yml`
  A cópia de `status.yml` dentro do seu worktree está desatualizada: não leia nem edite.

## Antes de começar, leia nesta ordem (caminhos absolutos do checkout principal)

1. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/003-fase-2a-paralelo/plan.md`: protocolo paralelo (identidade, worktree, estado único, reivindicação do pool, entrega).
2. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/003-fase-2a-paralelo/tasks.md`: decisões F1–F6 e os contratos. Foque na Trilha B e no Pool.
3. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/003-fase-2a-paralelo/status.yml`: estado atual.
4. `~/Projects/RogerFelipe/Octryx/docs/architecture.md` §9 (sessões, adapters por harness, requisitos do PTY).
5. `~/Projects/RogerFelipe/Octryx/docs/research/harness-capability-matrix.md` e os relatórios `harness-claude-code.md`, `harness-codex.md` e `harness-antigravity.md` na mesma pasta; e, no seu worktree, `spikes/harness-probes/` (probes da Fase 0, para gravar fixtures sem alterá-los).
6. No seu worktree: `crates/octryx-core/src/session.rs` (contrato compartilhado, não altere).

## Como trabalhar

- Ordem: sua trilha (`CHANGES_REQUESTED` primeiro, depois `ASSIGNED` com dependências satisfeitas); trilha sem nada elegível → tarefa do pool, **com a regra de reivindicação** do `plan.md`; nada elegível → preencha `handoff.grok-b` e pare.
- Ao começar: no `status.yml` compartilhado, `status: IN_PROGRESS`, `started_at` (data real via `date`) e evento `task.started` com `from: grok-b`.
- Cumpra todos os critérios de aceite e as decisões F1–F6. Altere só os caminhos permitidos.
- Entrega: `scripts/check.sh` → `git add` só dos caminhos da tarefa → `scripts/check-sensitive.sh` → commit `TASK-<id>: <título>` na sua branch → no `status.yml` compartilhado: `commit` (hash), `worker_notes`, `deliverables_done`, `evidence`, `checks_output`, `SUBMITTED`, `submitted_at`, evento `task.submitted`.
- **Não commite o `status.yml`.** Não adicione dependências nem altere o `Cargo.toml` da raiz ou o `Cargo.lock`; se precisar, abra uma pergunta.
- Siga para a próxima tarefa sem esperar a revisão do lead.
- Dúvida bloqueante: `questions` (com `from: grok-b`) + `BLOCKED`, e siga para outra tarefa.
- Ao parar: preencha `handoff.grok-b` (inclusive `protocol_learnings` sobre o trabalho em paralelo) e me diga em poucas linhas o que foi entregue e o que está pendente.

## Regras que não podem ser quebradas

- Releia o `status.yml` imediatamente antes de cada edição e edite só o bloco da sua tarefa; `questions` e `events` só recebem acréscimos no fim. O outro worker edita o mesmo arquivo ao mesmo tempo.
- Você não aprova tarefas e não altera `review` nem respostas em `questions`.
- Nunca troque de branch, faça merge, rebase, push, force ou mexa no worktree do outro worker ou no checkout principal (exceto o `status.yml` compartilhado).
- Não altere configurações globais de harnesses nem `~/.cargo/config.toml`. Sem auto-aprovação total nos harnesses que você testar.
- Fixtures e evidências de sessões reais sanitizadas; varredura obrigatória antes de cada commit.
- Testes automáticos não dependem de rede nem de harnesses instalados; testes com harness real ficam `#[ignore]`.
- Encerre todo processo que iniciar.

Comece agora pela leitura dos arquivos e depois pela TASK-B1.

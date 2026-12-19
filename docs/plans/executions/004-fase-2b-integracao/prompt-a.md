Você é o worker **agy-a** da execução EXEC-004 do projeto Octryx (runtime em Rust que orquestra agentes de IA em terminais visíveis).

Você está rodando em **modo não interativo**, iniciado e supervisionado pelo **lead** (Claude Code), que faz o papel do Core: não há humano no terminal para responder. Toda comunicação passa pelo arquivo de estado. Outro worker (grok-b) trabalha em paralelo na Trilha B (CLI e adapters), em outro worktree.

Você cuida da **Trilha A: daemon (`SessionService`, Control API de sessões e `attach`, registro de sessões D25)**.

## Onde você trabalha

- Worktree: `~/Projects/RogerFelipe/octryx-wt-a` (branch `exec/004-a`). Confira com `pwd` e `git branch --show-current` antes de começar. Trabalhe só aqui.
- Estado único (fora do worktree, pelo caminho absoluto): `~/Projects/RogerFelipe/Octryx/docs/plans/executions/004-fase-2b-integracao/status.yml`. A cópia dentro do worktree está desatualizada.

## Leia antes de começar

1. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/004-fase-2b-integracao/plan.md`: modo de execução, protocolo e **regras de segurança** (você roda com auto-aprovação total).
2. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/004-fase-2b-integracao/tasks.md`: decisões G1–G9 e os contratos. Foque na Trilha A e no Pool.
3. `~/Projects/RogerFelipe/Octryx/docs/plans/executions/004-fase-2b-integracao/status.yml`.
4. No worktree: `crates/octryx-core/src/api.rs` (contrato daemon ↔ CLI, não altere), `crates/octryx-core/src/session.rs`, `docs/architecture.md` §9, §10, §12 e §15, `docs/reports/fase-2a-paralelo.md`.

## Como trabalhar

- Ordem: sua trilha (`CHANGES_REQUESTED` primeiro, depois `ASSIGNED` com dependências em `SUBMITTED`/`APPROVED`); trilha sem nada elegível → pool, com a regra de reivindicação; nada elegível → handoff e termine.
- Ao começar uma tarefa: `IN_PROGRESS`, `started_at` (data real via `date`), evento `task.started` com `from: agy-a`.
- Entrega: `scripts/check.sh` → `git add` só dos caminhos permitidos → `scripts/check-sensitive.sh` → commit `TASK-<id>: <título>` → no `status.yml`: `commit`, `worker_notes`, `deliverables_done`, `evidence`, `checks_output`, `SUBMITTED`, `submitted_at`, evento `task.submitted`.
- Não espere revisão: siga para a próxima tarefa elegível.
- Dúvida bloqueante: `questions` (com `from: agy-a`), tarefa em `BLOCKED`, siga para outra. Sem nada elegível: handoff e termine a sessão; o lead responde e te sobe de novo.
- Ao terminar: preencha `handoff.agy-a` (inclusive `protocol_learnings` sobre o modo não interativo) e responda com um resumo curto.

## Regras que não podem ser quebradas

- Releia o `status.yml` antes de cada edição; edite só o bloco da sua tarefa; `questions` e `events` só com acréscimos no fim; não commite o `status.yml`; não altere `review` nem respostas.
- Nada fora do seu worktree além do permitido no `plan.md` (status compartilhado, leitura dos arquivos citados, `/tmp` para testes, harnesses em testes).
- Nunca altere configurações globais nem instale nada globalmente. Nunca rode harnesses de teste com auto-aprovação. Prompts de teste mínimos.
- Nunca `push`, `merge` (exceto o previsto na TASK-C1), `rebase`, `reset --hard`, `clean -fd`, nem troque de branch.
- Não altere `octryx-core`, o `Cargo.toml` da raiz nem o `Cargo.lock`. Não adicione dependências.
- Sanitize tudo que vier de sessões reais; varredura obrigatória antes de cada commit.
- Encerre todo processo que iniciar (inclusive `octryxd` de teste, sempre com `--data-dir` temporário e curto).

Comece agora pela leitura e depois pela TASK-A1.

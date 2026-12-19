# EXEC-003 — Fase 2, parte A: trilhas paralelas

> Primeira execução com **dois workers ao mesmo tempo**, de fornecedores diferentes, cada um no seu `git worktree`, compartilhando um único arquivo de estado. Além do código, esta execução testa na prática o que o Core do Octryx vai ter que resolver: isolamento entre agentes, reivindicação de tarefas, estado compartilhado e merge.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-003` |
| Fase do roadmap | [Fase 2 — Sessões visíveis](../../../architecture.md#fase-2--sessões-visíveis), parte A (componentes). A parte B (integração: daemon, launcher `octryx claude`, `Ctrl-]`) fica para a EXEC-004 |
| Lead (coordena, revisa e faz os merges) | Claude Code, no checkout principal, branch `exec/003-fase-2` |
| Worker `agy-a` | Antigravity (`agy`, `gemini-4-hydrogen-high`): **Trilha A**, worktree `../octryx-wt-a`, branch `exec/003-a` |
| Worker `grok-b` | Cursor Agent (`agent`, `grok-4.7-high`): **Trilha B**, worktree `../octryx-wt-b`, branch `exec/003-b` |
| Arquivo de estado (único) | `status.yml` **no checkout principal**, editado pelo caminho absoluto |
| Tarefas | [`tasks.md`](tasks.md) |
| Prompts | [`prompt-a.md`](prompt-a.md), [`prompt-b.md`](prompt-b.md) |

## Objetivo

1. **Trilha A:** crate `octryx-pty`, com sessões em pseudo-terminal, emulador de terminal, sinais OSC, resposta a `CSI 6 n`, ring buffer, logs, assinantes (attach) e um gerenciador de sessões.
2. **Trilha B:** crate `octryx-adapters`, com o plano de spawn por sessão e a detecção de estado de Claude Code, Codex, Antigravity e um adapter genérico.
3. **Pool:** pendências D21–D23 da Fase 1 e o relatório da execução, pegas por quem ficar livre primeiro.

A preparação já foi feita pelo lead (commit na `exec/003-fase-2`): tipos compartilhados em `octryx-core::session` (`SessionId`, `SessionState`, `SessionRole`, `StateChange`, `StateSource`, `OscSequence`, trait `ScreenView`), os dois crates novos com esqueleto e **todas as dependências previstas já travadas no `Cargo.lock`**.

## Critérios de saída da EXEC-003

| Id | Critério |
| --- | --- |
| X1 | Um harness real (Claude Code, Codex ou `agy`) roda numa `PtySession` com ambiente explícito, a tela é lida pelo `ScreenView` e a sessão é encerrada sem órfãos |
| X2 | Para cada um dos três harnesses, um fixture gravado de uma sessão real produz, no detector do adapter, a sequência esperada `Idle → Busy → Idle`, `NeedsAttention` num pedido de permissão e `Exited` no fim |
| X3 | Os testes das duas trilhas passam juntos depois do merge, sem processos órfãos |
| X4 | D21, D22 e D23 implementadas |
| X5 | Protocolo paralelo: as duas trilhas entregues sem nenhum arquivo em comum (fora o `status.yml`, que não é commitado por elas) e merge sem conflito de código |

## Protocolo paralelo

Base: o protocolo da [EXEC-002](../002-fase-1-core-bus/plan.md#protocolo-de-trabalho). O que muda:

### Identidade, worktree e branch

- Cada worker tem um id (`agy-a`, `grok-b`) e trabalha **só** no seu worktree e na sua branch. Nunca troque de branch nem mexa no worktree do outro ou no checkout principal (exceto o `status.yml`, abaixo).
- Os commits de tarefa vão na sua branch, com a mensagem `TASK-<id>: <título>` (ex.: `TASK-A1: PtySession básico`) ou `TASK-<id> (round N): ...`.
- **O lead faz os merges** das branches `exec/003-a` e `exec/003-b` na `exec/003-fase-2` depois de aprovar. Nunca faça merge, rebase ou push.

### Arquivo de estado único

- O estado vive **só** em:
  `~/Projects/RogerFelipe/Octryx/docs/plans/executions/003-fase-2a-paralelo/status.yml`
- A cópia que existe dentro do seu worktree **não deve ser lida nem editada**: está desatualizada.
- **Workers não commitam o `status.yml`.** Quem commita o estado é o lead. Logo depois de cada commit de tarefa, registre o hash no campo `commit`.
- Releia o arquivo **imediatamente antes** de cada edição e faça edições pontuais **só no bloco da sua tarefa**, em `questions` (acrescentar) e em `events` (acrescentar no fim). O outro worker está editando o mesmo arquivo ao mesmo tempo.
- Toda entrada em `events` e `questions` traz o seu id em `from`.

### Qual tarefa pegar

1. Tarefa da **sua trilha** em `CHANGES_REQUESTED`.
2. Próxima tarefa da **sua trilha** em `ASSIGNED`, na ordem, com dependências em `SUBMITTED` ou `APPROVED`.
3. Sua trilha sem tarefa elegível: tarefa do **pool** (`assignee: any`) elegível, seguindo a regra de reivindicação.
4. Nada elegível: preencha o seu bloco em `handoff.<seu-id>` e pare.

### Reivindicação de tarefas do pool

É um teste deliberado de concorrência. Para reivindicar:

1. Releia o arquivo. Se `claimed_by` não for `null`, a tarefa já tem dono: desista.
2. Preencha `claimed_by: <seu-id>`, `claimed_at` (data real), `status: IN_PROGRESS` e acrescente um evento `task.claimed`.
3. Espere 5 segundos e **releia**. Se `claimed_by` mudou para outro id, a reivindicação foi perdida: registre um evento `note` com o que viu e desista.
4. Se continuar com o seu id, a tarefa é sua.

### Entrega

Igual à EXEC-002, sem o `status.yml` no commit:

1. `scripts/check.sh` passando no seu worktree;
2. `git add` só dos caminhos permitidos da tarefa;
3. `scripts/check-sensitive.sh` passando;
4. commit;
5. no `status.yml` compartilhado: `commit`, `worker_notes`, `deliverables_done`, `evidence`, `checks_output`, `status: SUBMITTED`, `submitted_at` e o evento `task.submitted`.

**Não adicione dependências novas** nem altere `Cargo.toml` da raiz ou o `Cargo.lock`. Se precisar de uma dependência que não foi prevista, abra uma pergunta e siga para outra tarefa.

### Datas

Sempre reais: `date +"%Y-%m-%dT%H:%M:%S%z"` (fuso `-03:00`).

## Regras de segurança

- Não altere configurações globais de nenhum harness nem `~/.cargo/config.toml`.
- Não use auto-aprovação total nos harnesses que você **testar**. Prompts de teste mínimos.
- Fixtures e evidências gravadas de sessões reais **precisam ser sanitizadas** (e-mail, plano, caminhos com nome de usuário, ids de conta). A varredura é obrigatória antes de cada commit.
- Testes não dependem de rede, de harnesses instalados nem do home do usuário. Testes com harness real ficam marcados `#[ignore]` e documentados.
- Encerre todo processo que iniciar.
- Não edite `README.md`, `docs/architecture.md`, `docs/research/`, `docs/rascunhos/`, `scripts/`, os arquivos das execuções anteriores, nem `plan.md`, `tasks.md` e os prompts desta execução.

## Revisão e merge

O lead revisa cada entrega no worktree do worker (sem alterá-lo), roda os checks e testes próprios e registra o veredito. Ao fim, faz o merge de `exec/003-a` e `exec/003-b` na `exec/003-fase-2`, roda tudo de novo junto (X3) e mede a sobreposição de arquivos (X5).

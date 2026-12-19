# EXEC-002 — Fase 1: Core e bus

> Segunda execução manual no modelo do Octryx: o lead (Claude Code) coordena e revisa, o worker (Antigravity) executa, e o `status.yml` faz o papel do Core e do event bus. É a primeira execução que produz **código de produção** do Octryx.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-002` |
| Fase do roadmap | [Fase 1 — Core e bus](../../../architecture.md#fase-1--core-e-bus) |
| Lead (coordena e revisa) | Claude Code |
| Worker (executa) | Antigravity (`agy`, modelo `gemini-4-hydrogen-high`) |
| Branch de trabalho | `exec/002-fase-1` |
| Arquivo de tarefas | [`tasks.md`](tasks.md) |
| Arquivo de status | [`status.yml`](status.yml) |
| Prompt do worker | [`prompt.md`](prompt.md) |
| Execução anterior | [EXEC-001 — Fase 0](../001-fase-0-descoberta/plan.md) |

## Objetivo

Construir a fundação determinística do Octryx em Rust:

1. workspace Cargo com os primeiros crates;
2. tipos de domínio (task, evento, mensagem, veredito, subjects) com JSON Schemas gerados;
3. máquina de estados da task e a projeção de estado derivada do log (event sourcing);
4. event bus embutido em SQLite, com as garantias da [§6](../../../architecture.md#6-event-bus-embutido): durabilidade, dedup, consumers duráveis, ack, reentrega, limite de entregas, CAS e assinatura ao vivo sem polling;
5. daemon mínimo `octryxd` com Control API em Unix socket;
6. CLI mínima `octryx`.

**Critério de saída da Fase 1** (de [`architecture.md`](../../../architecture.md#fase-1--core-e-bus)): testes unitários da máquina de estados; transição inválida rejeitada; evento duplicado ignorado; consumer sem ack recebe reentrega; daemon reiniciado retoma do log.

**Fora do escopo:** PTY, sessões de agente, adapters, MCP, checks, launcher. Não crie crates vazios para fases futuras.

## Tarefas

| ID | Título | Depende de |
| --- | --- | --- |
| TASK-001 | Workspace Cargo e script de checks | — |
| TASK-002 | `octryx-core`: tipos de domínio, subjects e schemas | TASK-001 |
| TASK-003 | `octryx-core`: máquina de estados e projeção | TASK-002 |
| TASK-004 | `octryx-bus`: log, publish, dedup, assinatura e transações com CAS | TASK-002 |
| TASK-005 | `octryx-bus`: consumers duráveis, ack, reentrega e limite de entregas | TASK-004 |
| TASK-006 | `octryxd`: serviço do Core, Control API e recuperação | TASK-003, TASK-005 |
| TASK-007 | `octryx` CLI e testes ponta a ponta | TASK-006 |
| TASK-008 | Relatório da Fase 1 | TASK-001 a TASK-007 |

Contratos completos em [`tasks.md`](tasks.md). As decisões técnicas que o lead já tomou para esta fase estão na seção "Decisões desta execução" de `tasks.md`: siga-as. Se alguma se mostrar inviável, registre uma pergunta em vez de mudar por conta própria.

## Protocolo de trabalho

O protocolo é o mesmo da [EXEC-001](../001-fase-0-descoberta/plan.md#protocolo-de-trabalho), com os ajustes abaixo, que vieram dos aprendizados registrados no handoff dela.

### Papéis, estados e transições

Iguais aos da EXEC-001: o worker leva a tarefa até `SUBMITTED` (ou `BLOCKED`) e retoma tarefas em `CHANGES_REQUESTED`; o lead revisa e decide `APPROVED`, `CHANGES_REQUESTED`, `ESCALATED` ou `CANCELLED`. **Quem executa não aprova.**

### Qual tarefa pegar

1. Tarefa em `CHANGES_REQUESTED` tem prioridade.
2. Senão, a primeira em `ASSIGNED`, na ordem do arquivo, com dependências em `SUBMITTED` ou `APPROVED`.
3. Uma tarefa por vez.
4. Sem tarefa elegível: preencha o `handoff` e pare.

### Entrega

- Um commit por rodada, na branch `exec/002-fase-1`: `TASK-00X: <título curto>` ou `TASK-00X (round N): <o que mudou>`.
- O commit inclui os arquivos da tarefa e o `status.yml` em `SUBMITTED`.
- **Antes de cada commit**, rode na ordem:
  1. os `checks` da tarefa;
  2. `git add` só dos caminhos da tarefa e do `status.yml`;
  3. `scripts/check-sensitive.sh` (varre os arquivos staged; se falhar, mascare e repita).
- O hash do commit vai no campo `commit`, no commit seguinte. A última tarefa da sessão usa um commit `chore(status): ...` para isso e para o handoff.
- Nunca `git add -A`, push, force, rebase ou reescrita de commits entregues.

### Datas

**Use a data e hora reais**, obtidas com `date +"%Y-%m-%dT%H:%M:%S%z"` (ajustando o fuso para `-03:00`). Não estime horários.

### Arquivo de status compartilhado

- Releia o `status.yml` imediatamente antes de cada edição; faça edições pontuais.
- `events` é append-only.
- Não altere `review` nem respostas em `questions`.
- O lead pode deixar revisões no `status.yml` sem commitar. Ao editar depois disso, preserve as alterações dele; elas entram no seu próximo commit.

### Perguntas e handoff

Iguais aos da EXEC-001: `questions` para `ask`/`reply` (bloqueante → `BLOCKED` e siga para outra tarefa), `handoff` ao parar, incluindo `protocol_learnings`.

## Regras de segurança

- Não altere configurações globais (`~/.claude/`, `~/.codex/`, `~/.gemini/`, `~/.cargo/config.toml`, `~/.config/` …).
- Não use auto-aprovação total em nenhum harness.
- Não grave segredos nem dados pessoais em arquivos; a varredura é obrigatória antes de cada commit.
- Testes não podem depender de rede, de serviços externos nem do home do usuário: use diretórios temporários.
- Todo processo iniciado por testes deve ser encerrado ao final, inclusive em falha.
- Não edite `README.md`, `docs/architecture.md`, `docs/rascunhos/`, `docs/research/`, `scripts/check-sensitive.sh`, os arquivos da EXEC-001 nem `plan.md`, `tasks.md` e `prompt.md` desta execução. Propostas de mudança na arquitetura vão no relatório da TASK-008.

## Revisão

Para cada entrega, o lead confere o commit e o escopo, roda os checks e a varredura, avalia cada critério de aceite e registra o veredito em `review` com itens ligados ao critério (`acceptance_ref`). Revisões anteriores ficam em `review.previous_rounds`.

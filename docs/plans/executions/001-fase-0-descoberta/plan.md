# EXEC-001 — Fase 0: Descoberta

> Execução manual que **simula o próprio modelo do Octryx**: um *lead* coordena e revisa, um *worker* executa, e o estado vive num arquivo compartilhado que faz o papel do Core e do event bus. O que aprendermos aqui sobre o protocolo vale tanto quanto as entregas.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-001` |
| Fase do roadmap | [Fase 0 — Descoberta](../../../architecture.md#fase-0--descoberta) |
| Lead (coordena e revisa) | Claude Code |
| Worker (executa) | Antigravity (`agy`, modelo `gemini-4-hydrogen-high`) |
| Branch de trabalho | `exec/001-fase-0` |
| Arquivo de tarefas | [`tasks.md`](tasks.md) |
| Arquivo de status | [`status.yml`](status.yml) |
| Prompt do worker | [`prompt.md`](prompt.md) |

## Objetivo

Sair da Fase 0 com evidência concreta, e não suposições, sobre:

1. o que cada harness (`claude`, `codex`, `agy`) oferece para ser controlado por programa: configuração por sessão, hooks, MCP, saída estruturada, retomada, comportamento num PTY;
2. se a base técnica do Octryx em Rust funciona: abrir um harness num PTY, ler a tela, injetar texto e teclas, alternar entre sessões num mesmo terminal.

**Critério de saída da Fase 0** (de [`architecture.md`](../../../architecture.md)): matriz de capacidades por harness e spike de PTY funcionando com os três harnesses.

## Tarefas

| ID | Título | Depende de |
| --- | --- | --- |
| TASK-001 | Inicializar o repositório git | — |
| TASK-002 | Spike `pty-lab`: `pty-probe` (spawn, tela, injeção, roteiro) | TASK-001 |
| TASK-003 | Capacidades do Claude Code | TASK-002 |
| TASK-004 | Capacidades do Codex | TASK-002 |
| TASK-005 | Capacidades do Antigravity | TASK-002 |
| TASK-006 | Matriz consolidada de capacidades | TASK-003, TASK-004, TASK-005 |
| TASK-007 | Spike `mini-mux`: passthrough e tecla de prefixo | TASK-002 |

Os contratos completos (objetivo, critérios de aceite, caminhos permitidos, checks) estão em [`tasks.md`](tasks.md).

## Protocolo de trabalho

### Papéis

| Papel | Pode | Não pode |
| --- | --- | --- |
| **Worker** | Executar tarefas, commitar na branch de trabalho, atualizar no `status.yml` os campos da própria tarefa, fazer perguntas, registrar handoff | Aprovar a própria tarefa; alterar `review`; editar arquivos fora de `allowed_paths`; editar `docs/architecture.md`, `README.md` ou `docs/rascunhos/`; fazer push; alterar configuração global de qualquer harness |
| **Lead** | Atribuir, revisar, aprovar, pedir ajustes, responder perguntas, escalar, cancelar | Executar as tarefas do worker |
| **Humano** | Tudo; é quem leva as mensagens entre lead e worker nesta execução manual | — |

### Estados da tarefa

```
CREATED ─► ASSIGNED ─► IN_PROGRESS ─► SUBMITTED ─► REVIEWING ─► APPROVED
                          │   ▲                        │
                          │   └── CHANGES_REQUESTED ◄──┘   (round + 1)
                          ▼
                       BLOCKED          ESCALATED · CANCELLED (lead)
```

| Transição | Quem faz |
| --- | --- |
| `ASSIGNED → IN_PROGRESS` | Worker |
| `IN_PROGRESS → SUBMITTED` | Worker (junto com o commit da entrega) |
| `IN_PROGRESS → BLOCKED` | Worker (com motivo em `blockers` e, se couber, uma pergunta) |
| `CHANGES_REQUESTED → IN_PROGRESS` | Worker (incrementa `round`) |
| `SUBMITTED → REVIEWING → APPROVED / CHANGES_REQUESTED` | Lead |
| `BLOCKED → IN_PROGRESS`, `→ ESCALATED`, `→ CANCELLED` | Lead |

Isso espelha os princípios 2 e 3 da arquitetura: **quem executa não aprova**, e só o "Core" (aqui, o lead) decide transições de revisão.

### Qual tarefa pegar

1. Se houver tarefa em `CHANGES_REQUESTED`, ela tem prioridade.
2. Senão, a primeira tarefa em `ASSIGNED`, na ordem do arquivo, cujas dependências estejam em `SUBMITTED` ou `APPROVED`.
3. Uma tarefa por vez. Termine (ou bloqueie) antes de começar outra.
4. Se nenhuma tarefa estiver elegível, escreva o `handoff` e pare.

Se uma dependência que estava `SUBMITTED` voltar como `CHANGES_REQUESTED`, as tarefas que dependem dela podem precisar de ajuste. Anote isso nas `worker_notes` da tarefa afetada.

### Entrega

- **Um commit por rodada de tarefa**, na branch `exec/001-fase-0`, com a mensagem `TASK-00X: <título curto>` (rodadas seguintes: `TASK-00X (round N): <o que mudou>`).
- O commit inclui os arquivos da entrega **e** a atualização do `status.yml` para `SUBMITTED`.
- Antes de commitar, rode os `checks` da tarefa. Se algum falhar, corrija antes de entregar.
- `git add` apenas os caminhos da tarefa e o `status.yml`. Nunca `git add -A`.
- Nunca faça push, rebase de commits já entregues ou force.

### Arquivo de status compartilhado

O `status.yml` é escrito pelos dois lados. Para não sobrescrever o trabalho do outro:

- **Leia o arquivo de novo imediatamente antes de cada edição.**
- Faça edições pontuais nos campos da sua tarefa. Não reescreva o arquivo inteiro.
- `events` é **append-only**: só acrescente itens no fim; nunca altere ou remova itens existentes.
- Não altere campos de `review`, nem respostas em `questions`.

> Isso é exatamente o problema que o Core resolve no Octryx sendo o único escritor de estado. Se houver conflito durante a execução, registre como aprendizado no handoff.

### Perguntas (simulação de `ask` / `reply`)

- Para perguntar algo ao lead, acrescente um item em `questions` com `from: worker`, `to: lead`, `status: open` e registre um evento `question.asked`.
- Se a pergunta impede o avanço, mova a tarefa para `BLOCKED` e siga para outra tarefa elegível. Se não impede, continue e use a melhor suposição, registrando-a em `worker_notes`.
- O lead responde preenchendo `answer` e `status: answered`.

### Eventos (simulação do event bus)

Cada mudança relevante gera um item em `events`:

```yaml
- ts: "2026-11-20T14:05:00-03:00"
  from: worker            # worker | lead | human
  task: TASK-002
  type: task.submitted    # ver lista de tipos em status.yml
  note: "pty-probe com roteiro e 6 testes passando"
```

### Handoff

Ao parar (sem tarefas elegíveis, fim de sessão ou bloqueio geral), preencha `handoff` no `status.yml`: o que foi feito, o que falta, decisões pendentes e aprendizados sobre o protocolo.

## Regras de segurança

- **Não altere configurações globais** dos harnesses (`~/.claude/`, `~/.codex/`, `~/.gemini/`, `~/.config/` etc.). Use apenas mecanismos por sessão: flags, variáveis de ambiente, arquivos temporários dentro dos caminhos permitidos. Se algo só funcionar alterando config global, **não faça**: registre como achado e, se bloquear, pergunte.
- Testes que chamam modelos devem usar prompts mínimos (por exemplo, "responda apenas OK") para não gastar tokens à toa.
- Nunca use modos de auto-aprovação total (`--dangerously-skip-permissions`, `--dangerously-bypass-approvals-and-sandbox` e similares) nos harnesses testados.
- Nunca grave tokens, chaves ou credenciais em arquivos do repositório, inclusive em saídas capturadas. Se uma saída contiver algo sensível, mascare antes de salvar.
- Processos iniciados durante os testes devem ser encerrados ao final. Não deixe sessões órfãs.

## Revisão

Para cada entrega `SUBMITTED`, o lead:

1. confere o commit (`git show`) e se só os `allowed_paths` foram alterados;
2. roda os `checks` da tarefa;
3. avalia cada critério de aceite e registra o veredito em `review`, com itens apontando para o critério (`acceptance_ref`), no mesmo formato do veredito do Octryx.

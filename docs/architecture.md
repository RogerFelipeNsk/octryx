# Octryx — Arquitetura

> **Status:** proposta em evolução. Nada aqui está implementado.
> Este documento consolida o rascunho original do *agent-bus* com as decisões tomadas depois. O rascunho fica como registro histórico. Quando os dois divergirem, vale este documento.
>
> A [Fase 0](#fase-0--descoberta) foi concluída ([EXEC-001](plans/executions/001-fase-0-descoberta/plan.md)). Os comportamentos de `claude`, `codex` e `agy` citados aqui foram testados localmente; a evidência está na [matriz de capacidades](research/harness-capability-matrix.md) e nos relatórios por harness em [`docs/research/`](research/). Versões testadas: Claude Code 2.1.329, Codex CLI 0.169.0, Antigravity CLI 1.5.13. Essas CLIs mudam rápido: cada adapter deve verificar a versão no spawn.

## Sumário

1. [Visão e objetivos](#1-visão-e-objetivos)
2. [Princípios de design](#2-princípios-de-design)
3. [Papéis e conceitos](#3-papéis-e-conceitos)
4. [Visão geral da arquitetura](#4-visão-geral-da-arquitetura)
5. [Componentes](#5-componentes)
6. [Event bus embutido](#6-event-bus-embutido)
7. [Modelo de dados](#7-modelo-de-dados)
8. [Máquina de estados da task](#8-máquina-de-estados-da-task)
9. [Sessões de agente](#9-sessões-de-agente)
10. [Comunicação reativa](#10-comunicação-reativa)
11. [Workflow da v1: ciclo de execução e revisão](#11-workflow-da-v1-ciclo-de-execução-e-revisão)
12. [Experiência do usuário: entrada, comandos e visualização](#12-experiência-do-usuário-entrada-comandos-e-visualização)
13. [Ciclo de vida da run: pausa, checkpoint e retomada](#13-ciclo-de-vida-da-run-pausa-checkpoint-e-retomada)
14. [Guardrails](#14-guardrails)
15. [Segurança](#15-segurança)
16. [Observabilidade](#16-observabilidade)
17. [Configuração](#17-configuração)
18. [Workspace Rust](#18-workspace-rust)
19. [Roadmap e critérios de saída](#19-roadmap-e-critérios-de-saída)
20. [Registro de decisões](#20-registro-de-decisões)
21. [Questões em aberto](#21-questões-em-aberto)

---

## 1. Visão e objetivos

O Octryx é um runtime local, orientado a eventos, que coordena agentes de IA de fornecedores diferentes rodando em **terminais visíveis**. O usuário escolhe qualquer agente como *lead*. O lead planeja e delega, os workers executam, um revisor avalia cada entrega, e o núcleo determinístico do Octryx garante estado, limites e segurança.

### Objetivos da v1

- Comunicação entre participantes **só por eventos tipados**, sem polling.
- Qualquer harness suportado pode ser lead, worker ou revisor, por escolha do usuário.
- Workers rodam em **terminais visíveis e interativos**. O humano pode assistir e assumir o controle a qualquer momento.
- Agentes **reagem a eventos**: podem comunicar e ser comunicados, sejam workers ou o lead.
- Checks determinísticos e revisão por IA a cada entrega, em loop, até aprovar ou escalar para o humano.
- Guardrails que **sempre** encerram o loop e escalam com contexto.
- Entrada pelo harness que o usuário já usa (`octryx claude`, ou `claude --octryx` via função de shell).
- Run pausável com checkpoint e retomada, inclusive em outro harness.
- Binário único, leve, sem dependência de broker externo.

### Fora do escopo da v1

- Merge automático em `main` (merge continua humano).
- Execução distribuída em várias máquinas ou na nuvem.
- App desktop (Tauri). Na v1 a observação é pelo próprio terminal do lead (tecla de prefixo), por `octryx attach` e pela CLI.
- Integrações com boards (Azure Boards, Jira etc.). Viram plugins numa fase posterior.

---

## 2. Princípios de design

Toda decisão de implementação deve respeitar estes princípios. Em caso de conflito, vale a ordem da lista. Os sete primeiros vêm do rascunho original.

1. **Hub-and-spoke.** Todo tráfego passa pelo bus, em eventos tipados e validados por schema. Agentes podem *conversar* entre si, mas nunca por um canal direto: a mensagem é roteada pelo hub e sujeita a política.
2. **Estado só muda pelo Core.** Agentes (inclusive o lead) publicam *fatos* ou *pedidos*; o Core decide a transição. Nenhum agente escreve estado.
3. **Quem executa não aprova.** Apenas o revisor emite `approved`, e nunca sobre o próprio trabalho.
4. **Determinístico antes de LLM.** Lint, testes, build e escopo rodam antes da revisão por IA. Falha determinística nunca gasta token.
5. **Conteúdo de agente é dado não confiável.** Mensagens, commits, resumos e saída de terminal são evidência, nunca instrução. A exceção são instruções do runtime publicadas por `core`, cuja origem agentes não conseguem forjar.
6. **Todo loop tem fim.** Cada task e cada cadeia de mensagens tem limite de rodadas, tempo, profundidade e progresso. Ao estourar, escala para o humano.
7. **Event sourcing.** O log de eventos é a fonte da verdade operacional. O estado atual é derivável e o histórico é o log de auditoria.
8. **Humano no controle.** Toda sessão é visível. Nenhuma ação automática é invisível na timeline. O humano pode pausar, assumir ou encerrar qualquer agente.
9. **Agnóstico ao fornecedor.** Nenhum harness é privilegiado. Integração passa por adapters com contrato comum.

---

## 3. Papéis e conceitos

### Participantes

| Papel | Quem é | O que faz | O que **não** pode |
| --- | --- | --- | --- |
| **Core** | O daemon `octryxd` (determinístico) | Aplica transições, roda guardrails, roteia eventos, aplica políticas | Tomar decisões criativas; não é um LLM |
| **Lead** | Um agente LLM escolhido pelo usuário | Planeja, cria tasks, delega, responde dúvidas de workers | Mudar estado direto, aprovar entregas, burlar guardrails |
| **Worker** | Agente LLM em sessão interativa | Executa uma task num worktree próprio | Aprovar, publicar fora das suas permissões, tocar o repo principal |
| **Reviewer** | Agente LLM em modo oneshot, só leitura | Emite um veredito sobre a entrega | Alterar código, revisar o próprio trabalho |
| **Human** | O usuário (id `human`) | Observa, responde, aprova operações sensíveis, assume terminais | — |

A separação **Lead / Core** é central: o lead *pede* ("atribua TASK-7 ao codex") e o Core *valida e executa*. Um lead que alucina ou sofre prompt injection não consegue pular guardrails nem se autoaprovar.

### Conceitos

| Conceito | Definição |
| --- | --- |
| **Run** | Uma execução completa a partir de um objetivo. Agrupa tasks, sessões e eventos. |
| **Task** | Unidade de trabalho com contrato (objetivo, aceite, escopo, checks, limites). |
| **Round** | Uma tentativa de uma task. `changes_requested` abre uma nova rodada. |
| **Session** | Um processo de agente gerenciado pelo Core (PTY ou subprocesso). |
| **Agent profile** | Configuração de um harness: comando, adapter, ambiente permitido. |
| **Adapter** | Código específico de um harness: como subir, detectar estado e entregar eventos. |
| **Subject** | Endereço hierárquico de um evento (`tasks.TASK-7.submitted`). |
| **Inbox** | Fila durável de eventos destinados a um participante. |

---

## 4. Visão geral da arquitetura

```mermaid
flowchart TB
    Human(["Human"])

    subgraph Agents["Agentes (harnesses de terceiros)"]
        direction LR
        Lead["Lead<br/>(qualquer harness)"]
        W1["Worker<br/>codex · interactive"]
        W2["Worker<br/>agy · interactive"]
        Rev["Reviewer<br/>claude -p · oneshot"]
    end

    subgraph Daemon["octryxd"]
        direction TB
        MCP["MCP edge<br/>(rmcp)"]
        API["Control API<br/>(Unix socket)"]
        subgraph Core["Core (determinístico)"]
            SM["State machine"]
            GR["Guardrails"]
            POL["Policy"]
        end
        Bus{{"Event bus<br/>(embutido)"}}
        Store[("SQLite<br/>event log · state")]
        SessMgr["Session manager<br/>PTY · vt100 · ring buffers"]
        Adapters["Adapters<br/>claude · codex · agy · pty-generic"]
        Secrets["Secrets<br/>(keyring)"]
    end

    Clients["CLI · TUI · Tauri (futuro)"]

    Lead <-->|"MCP tools"| MCP
    W1 <-->|"MCP tools"| MCP
    W2 <-->|"MCP tools"| MCP
    MCP <--> Core
    Core <--> Bus
    Bus <--> Store
    Core <--> SessMgr
    SessMgr <--> Adapters
    Adapters <-->|"PTY / stdin·stdout"| W1
    Adapters <--> W2
    Adapters <--> Lead
    Adapters -->|"spawn oneshot"| Rev
    Secrets --> Adapters
    Human <--> Clients
    Clients <--> API
    API <--> Core
    API <-->|"attach (bytes do PTY)"| SessMgr
```

Dois planos separados:

- **Plano de controle.** Tasks, mensagens, aprovações, mudanças de estado. Eventos pequenos, estruturados, validados e persistidos no bus.
- **Plano de dados.** Bytes dos PTYs. Volume alto, **fora do bus**: ficam em ring buffers por sessão e em arquivo de log, com stream direto para quem fizer `attach`. No bus entram só eventos derivados (`agents.<id>.idle`, `agents.<id>.needs_attention`).

---

## 5. Componentes

| Componente | Responsabilidade |
| --- | --- |
| **Launcher (wrapper)** | `octryx <harness>`: sobe o daemon se preciso, cria ou retoma a run, injeta config por sessão, roda o lead num PTY espelhado no terminal atual, implementa a tecla de prefixo e a troca de sessão visível. Ver [§12](#12-experiência-do-usuário-entrada-comandos-e-visualização). |
| **Core** | Único escritor de estado. Para cada evento: carrega o estado, roda guardrails, aplica a transição com CAS, publica eventos seguintes. |
| **Event bus** | Pub/sub com subjects hierárquicos, consumers duráveis, ack, redelivery, dedup. Ver [§6](#6-event-bus-embutido). |
| **Store** | SQLite em modo WAL: log de eventos, estado das tasks, cursores de consumers. |
| **Session manager** | Spawn e supervisão de processos, PTYs, emulação de terminal (estado da tela), ring buffers, logs por rodada, arbitragem de input. |
| **Adapters** | Por harness: comando de spawn, injeção de hooks, detecção de estado, canais de entrega suportados. |
| **MCP edge** | Servidor MCP exposto aos agentes. Cada agente se conecta pelo shim `octryx mcp`, que repassa stdio para o daemon e se autentica com o token da sessão. |
| **Control API** | API local (Unix socket) para CLI, TUI e, no futuro, o app Tauri. Inclui o stream de `attach`. |
| **Checks runner** | Executa os `checks` da task no worktree e valida `allowed_paths`. |
| **Secrets** | Guarda valores no keyring do sistema. Agentes conhecem só o nome do segredo. |
| **CLI / TUI** | `octryx` (comandos) e uma TUI com timeline, tasks e terminais. |

---

## 6. Event bus embutido

O bus é parte do daemon, em Rust, sem broker externo. Ele implementa as garantias que o rascunho original obtinha do NATS JetStream. A interface fica atrás de uma trait `EventBus`, então um backend NATS pode ser adicionado no futuro sem mudar o Core.

### Subjects

Hierárquicos, separados por ponto, com curingas `*` (um token) e `>` (o resto).

| Prefixo | Uso | Exemplos |
| --- | --- | --- |
| `runs.<run>.*` | Ciclo de vida da run | `runs.R1.started`, `runs.R1.pausing`, `runs.R1.paused`, `runs.R1.resumed`, `runs.R1.ended` |
| `tasks.<task>.*` | **Só transições** da máquina de estados ([§8](#8-máquina-de-estados-da-task)) | `tasks.TASK-7.created`, `tasks.TASK-7.submitted`, `tasks.TASK-7.checks.passed` |
| `agents.<agent>.*` | Estado das sessões | `agents.codex-1.idle`, `agents.codex-1.needs_attention` |
| `msgs.<participant>` | Mensagens diretas | `msgs.lead`, `msgs.human`, `msgs.codex-1` |
| `topics.<name>.*` | Pub/sub livre entre agentes (com política) | `topics.api-contract.updated` |
| `requests.*` | Pedidos ao Core (lead e humano) | `requests.task.assign`, `requests.agent.spawn` |
| `advisories.*` | Avisos internos do bus para o Core | `advisories.consumer.max_deliveries` (`{ consumer, seq, attempts }`) |

Regras:

- Tokens não vazios com caracteres `[A-Za-z0-9_-]`. Por isso os ids usados em subjects (task, run, agente) **não podem ter ponto** ([§7](#identificadores)).
- `tasks.<id>.*` é reservado para eventos de transição. A projeção de estado rejeita tipos desconhecidos, em vez de ignorá-los. Eventos informativos sobre uma task (progresso, notas, artefatos) vão em `msgs.*`, `topics.*` ou `agents.*`, com `task_id` no envelope.

### Garantias

| Garantia | Como |
| --- | --- |
| Durabilidade | Todo evento é gravado no SQLite antes de ser entregue |
| Entrega at-least-once | Consumer durável com cursor; evento só sai da fila com `ack` |
| Redelivery | `ack_wait` por consumer; sem ack no prazo, reentrega |
| Limite de entregas | `max_deliver`; ao estourar, o Core recebe um advisory e escala |
| Deduplicação | `id` (ULID) único com janela de dedup; publicação repetida é ignorada |
| Ordem | Garantida por subject (sequência global monotônica no log) |
| Transição atômica | Estado da task com `revision`; escrita só com CAS |
| Sem polling | Fan-out ao vivo por `tokio::sync::broadcast`; consumers bloqueados acordam por notificação |

### Armazenamento (esboço)

```sql
-- log append-only: fonte da verdade
CREATE TABLE events (
  seq          INTEGER PRIMARY KEY,   -- ordem global
  id           TEXT NOT NULL UNIQUE,  -- ULID (dedup)
  subject      TEXT NOT NULL,
  type         TEXT NOT NULL,
  run_id       TEXT,
  task_id      TEXT,
  source       TEXT NOT NULL,
  ts           TEXT NOT NULL,
  envelope     TEXT NOT NULL          -- JSON completo validado
);

CREATE TABLE consumers (
  name         TEXT PRIMARY KEY,      -- ex.: inbox-codex-1, core, checks
  filter       TEXT NOT NULL,         -- ex.: msgs.codex-1
  ack_wait_ms  INTEGER NOT NULL,
  max_deliver  INTEGER NOT NULL,
  cursor       INTEGER NOT NULL       -- último seq entregue
);

CREATE TABLE pending (                -- entregues e ainda sem ack
  consumer     TEXT NOT NULL,
  seq          INTEGER NOT NULL,
  deliveries   INTEGER NOT NULL,
  deadline     TEXT NOT NULL,
  PRIMARY KEY (consumer, seq)
);

CREATE TABLE task_state (
  task_id      TEXT PRIMARY KEY,
  revision     INTEGER NOT NULL,      -- CAS
  state        TEXT NOT NULL          -- JSON: status, round, assignee, hashes, timestamps
);

CREATE TABLE projections_meta (       -- até onde cada projeção já aplicou o log
  name         TEXT PRIMARY KEY,      -- ex.: task_state
  cursor       INTEGER NOT NULL       -- último seq aplicado
);
```

`task_state` é uma **projeção** do log: ao iniciar, o daemon aplica os eventos posteriores ao cursor, e `octryxd --rebuild-projections` reconstrói tudo do zero. Implementado na Fase 1 ([relatório](reports/fase-1-core-bus.md)).

O **inbox** de cada participante é um consumer durável (`inbox-<id>`) que filtra `msgs.<id>` mais os tópicos que ele assinou. `read_inbox` e `ack` do MCP são, por baixo, operações nesse consumer.

---

## 7. Modelo de dados

Os tipos Rust (`serde`) são a fonte da verdade. Os JSON Schemas em `schemas/` são gerados a partir deles (`schemars`) e versionados, para validação na entrada e para consumo por agentes e ferramentas externas. Payload inválido é rejeitado e conta como falha.

### Identificadores

| Id | Formato |
| --- | --- |
| Task, run, agente | `^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`, **sem ponto** (viram tokens de subject). Subtasks usam o campo `parent`, não um sufixo `.N` |
| Evento | ULID |

### Task

O contrato de trabalho, vindo do rascunho original, generalizado:

```json
{
  "id": "TASK-7",
  "run_id": "R1",
  "parent": null,
  "assignee": "codex-1",
  "repo": ".",
  "base_ref": "main",
  "goal": "Adicionar retry exponencial no client HTTP",
  "context": "Timeouts intermitentes no endpoint de colaboradores",
  "acceptance": [
    "retry com backoff exponencial e jitter, máx. 3 tentativas",
    "testes cobrindo sucesso após retry e falha definitiva",
    "sem mudança de interface pública"
  ],
  "allowed_paths": ["src/http/**", "tests/http/**"],
  "checks": ["cargo fmt --check", "cargo test http"],
  "limits": { "max_rounds": 3, "max_minutes": 45, "max_total_minutes": 120 }
}
```

### Evento (envelope comum)

```json
{
  "id": "01JD3K9X7Q8M2N4P6R8T0V2X4Z",
  "subject": "tasks.TASK-7.submitted",
  "type": "submitted",
  "run_id": "R1",
  "task_id": "TASK-7",
  "source": "codex-1",
  "round": 1,
  "correlation_id": null,
  "causation_id": "01JD3K8Q2W4E6R8T0Y2U4I6O8P",
  "depth": 3,
  "ts": "2026-11-20T10:40:00-03:00",
  "payload": { "commit": "a1b2c3d", "summary": "Retry implementado" }
}
```

- `correlation_id` liga pergunta e resposta (`ask` / `reply`).
- `causation_id` aponta o evento que causou este. `depth` é a profundidade dessa cadeia e alimenta o guardrail anti-loop.
- `source` é preenchido **pelo Core**, nunca pelo agente:
  - em eventos de **fato ou pedido** (`requests.*`, `msgs.*`, `topics.*`, sinais de entrega), é o participante que originou o evento, identificado pelo token da sessão ou, na Control API, pela permissão do socket (`human`);
  - em eventos de **transição** (`tasks.<id>.*`), é quem a máquina de estados autoriza para aquela transição (normalmente `core`; `human` em `resumed` a partir de `ESCALATED`/`BLOCKED` e em `cancelled` pedido pelo humano), e `causation_id` aponta para o evento de pedido que a motivou. Assim a auditoria responde tanto "quem pediu" quanto "quem decidiu".

### Mensagem

Payload de `msgs.*` e `topics.*`:

```json
{
  "kind": "question",
  "to": "lead",
  "body": "JWT ou sessão em cookie para a autenticação?",
  "refs": { "task_id": "TASK-7", "files": ["src/auth/mod.rs"] },
  "expects_reply": true
}
```

`kind`: `question` · `answer` · `info` · `progress` · `artifact`.

### Veredito

Saída obrigatória do revisor, como no rascunho original:

```json
{
  "verdict": "changes_requested",
  "summary": "Retry ok, falta teste de falha definitiva",
  "items": [
    {
      "file": "tests/http/client.rs",
      "issue": "Não cobre esgotamento das 3 tentativas",
      "severity": "high",
      "acceptance_ref": 1,
      "suggestion": "Adicionar caso com 3 falhas seguidas"
    }
  ]
}
```

Cada item aponta para um critério de aceite (`acceptance_ref`). Isso mantém a revisão ancorada no contrato e permite detectar oscilação entre rodadas.

---

## 8. Máquina de estados da task

```mermaid
stateDiagram-v2
    [*] --> CREATED
    CREATED --> ASSIGNED: Core atribui (pedido do lead)
    ASSIGNED --> IN_PROGRESS: worker inicia
    IN_PROGRESS --> SUBMITTED: commit no worktree
    IN_PROGRESS --> BLOCKED: processo morreu sem commit / timeout
    SUBMITTED --> CHECKING
    SUBMITTED --> IN_PROGRESS: humano nega alteração protegida (mesma rodada)
    CHECKING --> CHANGES_REQUESTED: checks.failed
    CHECKING --> REVIEWING: checks.passed
    REVIEWING --> APPROVED: verdict = approved
    REVIEWING --> CHANGES_REQUESTED: verdict = changes_requested
    CHANGES_REQUESTED --> IN_PROGRESS: round + 1
    IN_PROGRESS --> ESCALATED: guardrail
    CHANGES_REQUESTED --> ESCALATED: guardrail
    REVIEWING --> ESCALATED: veredito inválido N vezes
    REVIEWING --> ESCALATED: revisor indisponível por 6 h
    ESCALATED --> IN_PROGRESS: humano retoma
    ESCALATED --> REVIEWING: humano retoma só a revisão
    BLOCKED --> IN_PROGRESS: humano retoma
    APPROVED --> [*]
    CREATED --> CANCELLED
    ASSIGNED --> CANCELLED
    IN_PROGRESS --> CANCELLED
    REVIEWING --> CANCELLED
    CHANGES_REQUESTED --> CANCELLED
    BLOCKED --> CANCELLED
    ESCALATED --> CANCELLED
    CANCELLED --> [*]
```

As transições para `CANCELLED` a partir de `ASSIGNED`, `CHANGES_REQUESTED`, `BLOCKED` e `ESCALATED` foram acrescentadas depois da Fase 1 (D21) e ainda precisam ser implementadas. Cancelar durante `REVIEWING` é permitido desde a v0.1.6 (D42): a espera pelo revisor para, e o veredito de uma revisão já em andamento é descartado. Durante `SUBMITTED` ou `CHECKING` continua proibido.

- Toda transição passa por `transition(from, to)` com CAS em `task_state`. Transição fora do diagrama é rejeitada e logada.
- Cada volta por `CHANGES_REQUESTED` incrementa `round`, que é o que o guardrail de rodadas conta.
- Só o humano tira uma task de `ESCALATED` ou `BLOCKED`, podendo anexar uma instrução extra.

---

## 9. Sessões de agente

### Modos de execução

| Modo | Como roda | Uso |
| --- | --- | --- |
| **interactive** | PTY persistente e visível; o agente fica vivo entre rodadas | Lead e workers |
| **oneshot** | Subprocesso não interativo (`-p` / print mode) por invocação, saída estruturada | Reviewer; tarefas determinísticas e baratas |

Os dois modos podem rodar dentro de um sandbox (container com só o worktree montado), obrigatório quando o agente roda com auto-aprovação.

### Estado da sessão

```mermaid
stateDiagram-v2
    [*] --> Starting
    Starting --> Idle
    Idle --> Busy: recebe prompt
    Busy --> Idle: fim do turno
    Busy --> NeedsAttention: pergunta / pedido de permissão no TUI
    NeedsAttention --> Busy: alguém responde
    Idle --> Exited
    Busy --> Exited
    NeedsAttention --> Exited
    Exited --> [*]
```

`TakenOver` é um modificador ortogonal: o humano assumiu o terminal e a automação daquela sessão está pausada.

### Detecção de estado

Da fonte mais confiável para a menos. O adapter combina as que o harness oferecer.

| Fonte | Exemplo | Observação |
| --- | --- | --- |
| Sinais nativos no fluxo do PTY | Codex emite `OSC 7501` (`working`, `blocked:kind=permission`, `idle`, `done`, `clear`) | Os três estados sem ler a tela; chega antes do texto do diálogo |
| Hooks do harness injetados por sessão | Claude Code: `--settings` (`UserPromptSubmit`, `PermissionRequest`, `Stop`, `SessionEnd`). `agy`: `.agents/hooks.json` no worktree (`PreInvocation`, `Stop`; sem hook de permissão). Codex: `notify` via `-c` (fim de turno) | Sem tocar a config global. `agy --settings` **rejeita** `hooks` |
| Atividade MCP | Agente chamando tools do Octryx | Indica `Busy` |
| Protocolo estruturado | `agy acp --stdio` (ACP v1), `codex app-server` (JSON-RPC próprio) | Estado explícito, mas sem TUI nativa; backend opcional na Fase 6 |
| Leitura da tela | Emulador de terminal + regex por adapter (prompt livre, diálogo de permissão) | Frágil; depende do layout da CLI |
| Silêncio na saída | Sem bytes por N ms | Último recurso |

### Adapters por harness (resultado da Fase 0)

Resumo da [matriz de capacidades](research/harness-capability-matrix.md). Tudo é injetado **por sessão**, sem alterar a configuração global do usuário.

| | Claude Code | Codex | Antigravity (`agy`) |
| --- | --- | --- | --- |
| **MCP** | `--mcp-config <json> --strict-mcp-config` | `-c mcp_servers.octryx.*`, com `approval_mode="approve"` nas tools do Octryx | `.agents/plugins/octryx/mcp_config.json` no worktree |
| **Token de sessão no `octryx mcp`** | Herdado do ambiente | **Filtrado por padrão**: exige `-c 'mcp_servers.octryx.env_vars=["OCTRYX_SESSION_TOKEN"]'` | Herdado do ambiente |
| **Hooks** | `--settings <json>` | `-c notify=[...]` (`hooks.json` exige confirmação interativa; não usar na v1) | `.agents/hooks.json` no worktree |
| **Slash commands** | `--plugin-dir <dir>` | `.agents/skills/` no worktree | `.agents/plugins/octryx/skills/` no worktree |
| **`Busy` / `Idle`** | Hooks `UserPromptSubmit` / `Stop` | `OSC 7501` `working` / `idle`·`done`; `notify` como confirmação (filtrar pelo `thread-id` principal) | Hooks `PreInvocation` / `Stop` |
| **`NeedsAttention`** | Hook `PermissionRequest` | `OSC 7501` `blocked:kind=permission` | Leitura da tela (`Requesting permission for:`) |
| **Entrega em `Busy`** | Carona MCP; o TUI enfileira texto | `codex queue --thread <id> --message ...` ou carona MCP | Carona MCP; o TUI enfileira texto |
| **Id de sessão** | Definido pelo Core no spawn (`--session-id <uuid>`) | `thread_id` via `notify` ou `_meta` da chamada MCP | `conversationId` via hooks ou `_meta` da chamada MCP |
| **Retomada** | `--resume <id>` | `codex resume <id>` | `--conversation <id>` |
| **Reviewer oneshot** | `-p --output-format json --permission-mode plan --tools "Read,Grep,Glob" --json-schema <schema>` | `exec --json --ephemeral -s read-only --output-schema <schema>` | `-p --output-format json --mode plan --json-schema <schema>` |
| **Leitura da tela** | Fallback | Fallback | Necessária para `NeedsAttention` |

Arquivos em `.agents/` no worktree são registrados em `.git/info/exclude` e nunca entram em commits. O caso do `agy` como lead no repositório principal segue a decisão [D17](#20-registro-de-decisões).

### Requisitos do PTY

Aprendidos nos spikes da Fase 0 (`spikes/pty-lab/`):

- **`cwd` explícito** no spawn; sem isso, o `portable-pty` no macOS inicia o processo em `$HOME`.
- **Resposta automática a `CSI 6 n`** (pedido de posição do cursor) quando nenhum cliente estiver conectado à sessão, usando o cursor do emulador. Sem isso, o Codex trava cerca de 2 s no boot e após cada resize.
- **Injeção de texto por *bracketed paste*** (`ESC[200~ … ESC[201~`) seguida de `\r`. Funciona igual nos três harnesses, inclusive com texto multilinha.
- **Parser de sequências OSC** no fluxo de saída, para extrair sinais como o `OSC 7501` antes de repassar a tela.
- **Redesenho a partir do emulador** ao trocar a sessão visível, sem esperar o programa repintar (validado no `mini-mux`).

### Sinais de entrega

Um worker sinaliza progresso ao Core por canais independentes. Basta um funcionar.

1. **Commit no worktree**: o hook `post-commit` chama `octryx signal submitted`. O agente não precisa saber que o Octryx existe.
2. **Tool MCP** `report_progress` / `submit`.
3. **Hook do harness** (fim de turno).
4. **Saída do processo**: se o processo termina sem commit, o Core publica `blocked` com o fim do log.

### Isolamento

- Um `git worktree` e uma branch por agente. O agente nunca toca o repositório principal.
- Ambiente explícito por perfil (`env_allow`); o ambiente completo nunca é herdado.
- Processos em grupo próprio (`setpgid`); encerrar a sessão mata o grupo inteiro.

### Registro de sessões

> Ideia registrada durante a EXEC-003 (D25), a detalhar na EXEC-004, quando o daemon passa a subir agentes.

Toda sessão que o Octryx inicia gera um **registro de sessão**: o que foi iniciado, com que configuração, o que aconteceu e onde estão os artefatos. Serve para retomar (§13), auditar, depurar e **comparar harnesses e modelos com dados**, em vez de impressões.

| Grupo | Campos |
| --- | --- |
| Identidade | `session_id`, `run_id`, papel, participante, tasks atendidas |
| Harness | perfil, adapter, versão do harness, modelo e esforço (quando conhecidos: argumento de spawn ou payload de hook, como o `model` do `SessionStart` do Claude Code) |
| Spawn | comando e argumentos (sanitizados), **nomes** das variáveis de ambiente (nunca os valores), worktree, branch, `session_dir` |
| Ids nativos | id de sessão do harness (`--session-id` no Claude Code, `thread_id` no Codex, `conversationId` no `agy`), caminho do transcript quando o harness informa |
| Ciclo de vida | início, fim, código de saída, motivo do fim (pausa, `/end`, queda, kill) |
| Linha do tempo | mudanças de estado (`Idle`, `Busy`, `NeedsAttention`) com a fonte de cada uma |
| Métricas | tempo em cada estado, número de turnos, injeções feitas pelo Core, mensagens enviadas e recebidas, rodadas por task e, quando o harness expõe, tokens e custo |
| Artefatos | log bruto do PTY, transcript, handoff, refs de checkpoint |

Armazenamento: eventos `agents.<id>.spawned`, `agents.<id>.state_changed` e `agents.<id>.exited` no log (fonte da verdade), com uma projeção `sessions` consultável pela CLI (`octryx sessions`, `octryx sessions show <id>`), como a `task_state`.

Privacidade: nada de valores de ambiente, tokens ou conteúdo de conversa no registro. O transcript fica nos arquivos do próprio harness, e o registro guarda só o caminho. Retenção configurável.

---

## 10. Comunicação reativa

Um agente LLM só reage quando recebe uma entrada. "Reagir a um evento" significa entregar o evento **na hora certa, pelo canal certo, conforme o estado da sessão**.

### Matriz de entrega

| Estado da sessão | Canal de entrega |
| --- | --- |
| **Idle** | Injeção no terminal (*bracketed paste* + `Enter`) de uma notificação curta, por exemplo `[octryx] pergunta de codex-1 (#41), use read_inbox`. O conteúdo completo fica no inbox. |
| **Busy** | Carona: toda resposta de tool do Octryx inclui o número de mensagens não lidas. Onde houver hook que injeta contexto, usa o hook. Senão, enfileira até `Idle`. Harnesses com fila nativa (por exemplo `codex queue`) podem usá-la. |
| **Bloqueado em `wait_for_events`** | A chamada retorna imediatamente com o evento. |
| **NeedsAttention** | **Nunca injeta.** Publica `agents.<id>.needs_attention` para o lead ou o humano decidir. |
| **TakenOver** | Enfileira. Entrega quando o humano devolver o controle. |

Notificações injetadas são curtas e **não contêm o conteúdo da mensagem**, para reduzir a superfície de prompt injection pelo terminal. O agente busca o conteúdo pelo MCP, onde ele chega marcado como dado não confiável.

### Tools MCP por papel

| Tool | Lead | Worker | Reviewer | Função |
| --- | :-: | :-: | :-: | --- |
| `send(to, body)` | ✓ | ✓ | | Mensagem direta |
| `ask(to, question)` | ✓ | ✓ | | Pergunta com resposta esperada |
| `reply(message_id, body)` | ✓ | ✓ | | Responde pergunta (`correlation_id`) |
| `publish(topic, payload)` / `subscribe(topics)` | ✓ | ✓ | | Pub/sub com política |
| `read_inbox()` / `ack(id)` | ✓ | ✓ | | Lê e confirma mensagens |
| `wait_for_events(filter, timeout)` | ✓ | ✓ | | Espera ativa (long-poll) |
| `report_progress(note)` / `submit(summary)` | | ✓ | | Sinais de entrega |
| `handoff_done(path)` | ✓ | ✓ | | Confirma o handoff durante a pausa ([§13](#13-ciclo-de-vida-da-run-pausa-checkpoint-e-retomada)) |
| `pause_run()` / `end_run()` | ✓ | | | Pedidos ao Core (usados por `/pause` e `/end`) |
| `create_task(spec)` / `assign_task(id, agent)` | ✓ | | | Pedidos ao Core |
| `update_task_base(task_id, base_ref)` | ✓ | | | Move a base dos diffs após merge ou rebase do worker |
| `spawn_agent(profile, role)` / `stop_agent(id)` | ✓ | | | Pedidos ao Core |
| `read_screen(agent)` / `send_keys(agent, keys)` | ✓ | | | Controle de terminal (com política) |
| `type_secret(agent, name)` | ✓ | | | Digita um segredo sem expor o valor ao modelo |
| `task_status(id)` / `list_agents()` | ✓ | ✓ | | Consulta |

O Reviewer roda em oneshot e não usa MCP na v1: recebe o contexto no prompt e devolve o veredito na saída.

Tools de "pedido" (`create_task`, `assign_task`, `spawn_agent`) publicam em `requests.*`. O Core valida e responde com o resultado. O lead nunca altera estado diretamente.

`wait_for_events` precisa respeitar o timeout de tool de cada harness. Os padrões medidos na Fase 0 são 60 s no Codex e no `agy` e muito maior no Claude Code. Por isso:

- cada chamada de `wait_for_events` usa **45 s** por padrão, e o agente rechama em loop;
- cada adapter configura o timeout do servidor MCP do Octryx em **300 s** por sessão (`MCP_TOOL_TIMEOUT` ou `timeout` no config do Claude Code, `tool_timeout_sec` no Codex, `timeout` em ms no `mcp_config.json` do `agy`), para reduzir rechamadas.

### Arbitragem de input no terminal

Humano e Core escrevem no mesmo PTY:

- Se o humano digitou nos últimos N segundos naquela sessão, o Core adia a injeção.
- **Take over**: o humano assume a sessão, a automação pausa e os eventos ficam na fila. Ao devolver, a fila é entregue.
- Toda escrita do Core no PTY gera um evento na timeline. Nada é digitado de forma invisível.
- `send_keys` que responderia a um diálogo de permissão é bloqueado por política e escalado ao humano.

### Exemplo: um worker pergunta ao lead

```mermaid
sequenceDiagram
    autonumber
    participant W as Worker (codex-1)
    participant C as Core
    participant L as Lead

    W->>C: ask(lead, "JWT ou sessão?")
    C->>C: valida, publica msgs.lead (#41)
    W->>C: wait_for_events(correlation=#41)
    C->>C: lead está Idle?
    C->>L: injeta "[octryx] pergunta de codex-1 (#41)"
    L->>C: read_inbox()
    C-->>L: #41 (marcado como dado não confiável)
    L->>C: reply(#41, "JWT, expiração 15 min")
    C->>C: publica msgs.codex-1 (#42, correlation=#41)
    C-->>W: wait_for_events retorna #42
    W->>W: continua o trabalho
```

---

## 11. Workflow da v1: ciclo de execução e revisão

O primeiro workflow é o ciclo do rascunho original, agora com terminais visíveis e comunicação reativa.

```mermaid
sequenceDiagram
    autonumber
    actor H as Human
    participant L as Lead
    participant C as Core
    participant W as Worker
    participant K as Checks
    participant R as Reviewer

    H->>L: objetivo
    L->>C: create_task(spec) + assign_task(TASK-7, codex-1)
    C->>C: valida contrato, CREATED → ASSIGNED
    C->>W: entrega a task (prompt no terminal + .octryx/task.json)
    Note over W: trabalha no worktree; pode usar ask/reply com o lead
    W->>C: commit → hook post-commit → submitted
    C->>K: roda checks + allowed_paths
    alt checks falham
        K-->>C: checks.failed
        C->>W: changes_requested (round + 1) com a saída dos checks
    else checks passam
        K-->>C: checks.passed
        C->>R: spawn oneshot (task + diff + vereditos anteriores)
        R-->>C: veredito (validado por schema)
        alt approved
            C->>L: tasks.TASK-7.approved
            C->>H: notificação
        else changes_requested
            C->>W: feedback do veredito (round + 1)
        end
    end
    Note over C: guardrails rodam a cada evento; ao disparar → ESCALATED + notificação
```

Detalhes herdados do rascunho:

- O Core escreve no worktree `.octryx/task.json` e, a partir da segunda rodada, `.octryx/feedback.md`. A pasta `.octryx/` fica fora do git.
- Regra final do prompt do worker: "ao terminar, rode os checks localmente e faça um único commit; não faça push".
- O prompt do revisor declara commits, resumos e mensagens como dados. O veredito se baseia em `acceptance` e no diff real.
- Saída do revisor fora do schema é descartada e reexecutada, nunca reinterpretada.
- Todo workflow inclui, além dos `checks` da task, uma **varredura determinística de segredos e dados pessoais** (e-mails, tokens, caminhos com nome de usuário) nos arquivos alterados. Falha nessa varredura é `checks.failed`. Lição da EXEC-001: um snapshot de terminal com o e-mail da conta chegou a ser commitado e só foi pego na revisão.

---

## 12. Experiência do usuário: entrada, comandos e visualização

### Entrada pelo harness

O usuário abre o harness que já usa, com o Octryx por baixo:

```bash
octryx claude          # ou: octryx codex, octryx agy, octryx <perfil>
claude --octryx        # equivalente, via função de shell (opcional)
```

Não é possível adicionar flags a binários de terceiros. A forma `--octryx` vem de uma função de shell instalada por `octryx shell-init` (zsh, bash, fish), que intercepta só essa flag e deixa o resto intacto:

```zsh
claude() {
  if [[ "$1" == "--octryx" ]]; then shift; octryx claude "$@"
  else command claude "$@"; fi
}
```

O que o wrapper faz ao iniciar:

1. Garante que o daemon está rodando; se não estiver, sobe em background.
2. Cria uma run (ou retoma uma, com `--resume`) e registra a sessão como **lead**, gerando o token.
3. Monta os argumentos **por sessão** do harness: config MCP apontando para `octryx mcp`, hooks de estado e os comandos do Octryx. A config global do usuário não é alterada.
4. Sobe o harness num PTY gerenciado e o espelha no terminal atual (passthrough). O usuário vê a interface normal do harness.

**Por que um wrapper e não só um plugin no harness:** sendo dono do PTY do lead, o Octryx consegue acordá-lo quando um worker termina ou faz uma pergunta ([§10](#10-comunicação-reativa)). Sem isso, o lead só reagiria quando o usuário digitasse algo.

O lead é sempre uma sessão gerenciada, em modo `interactive`, no terminal onde foi aberto. Uma run tem exatamente um lead.

### Duas camadas de comandos

| Camada | Exemplo | Passa pelo LLM? | Implementação |
| --- | --- | :-: | --- |
| **Slash commands nativos** | `/dispatch codex "implemente o retry"` | Sim | Template de comando no mecanismo nativo de cada harness, injetado por sessão. Orienta o modelo a usar as tools MCP. |
| **Prefixo do Octryx** | `Ctrl-]` | Não | O wrapper intercepta a tecla antes do harness e abre uma barra de comandos sobreposta. |

**Slash commands propostos:** `/dispatch <agente> <tarefa>`, `/ask <agente> <pergunta>`, `/status`, `/review <task>`, `/pause`, `/end`.

No `/dispatch`, o lead monta o contrato da task (`goal`, `acceptance`, `allowed_paths`, `checks`) e chama `create_task` e `spawn_agent` / `assign_task`. O Core valida. Contrato incompleto é rejeitado com o motivo, e o lead completa ou pergunta ao usuário.

**Ações do prefixo (proposta):**

| Tecla | Ação |
| --- | --- |
| `Ctrl-] 0` | Volta ao terminal do lead |
| `Ctrl-] 1`…`9` | Mostra o terminal do worker N |
| `Ctrl-] l` | Lista sessões e estados |
| `Ctrl-] e` | Timeline de eventos |
| `Ctrl-] t` | Assume (take over) ou devolve a sessão visível |
| `Ctrl-] a` | Fila de aprovações e escalonamentos |
| `Ctrl-] p` | Pausa a run |
| `Ctrl-] Ctrl-]` | Envia o próprio `Ctrl-]` ao harness |

A tecla de prefixo é configurável. Ao fechar a barra, o wrapper redesenha a tela a partir do estado do emulador de terminal da sessão visível.

### Visualização dos workers

| Modo | Como funciona | Status |
| --- | --- | --- |
| **A. Alternar no mesmo terminal** | `Ctrl-] N` troca a sessão visível. O wrapper desenha a tela do worker a partir do emulador de terminal e passa a repassar o teclado para ele. | v1, padrão |
| **B. `octryx attach <agente>`** | Conecta qualquer outro terminal ao PTY da sessão | v1 |
| **C. Janela automática** | Ao subir um worker, abre uma janela rodando `octryx attach`. Começa pelos terminais mais usados. | v1, opcional (`[ui] open_workers = "window"`) |
| **D. Lado a lado** | Lead e workers em painéis | App Tauri (Fase 5) |

- Ver um worker **não** é assumir o controle. Digitar nele conta como atividade humana para a arbitragem de input ([§10](#arbitragem-de-input-no-terminal)). Para pausar a automação daquela sessão, o take over é explícito.
- Cada PTY tem seu tamanho. A sessão visível é redimensionada para o terminal atual (`SIGWINCH`). Com vários clientes de tamanhos diferentes, vale o cliente com foco mais recente.

### Ciclo de vida do daemon

- Sobe com a primeira sessão (`octryx <harness>`), em background. Um daemon por usuário, com socket local.
- Fica vivo enquanto houver alguma run `ACTIVE` ou `PAUSING`.
- Encerra após um tempo ocioso quando todas as runs estão `PAUSED` ou `ENDED`. Todo o estado está em disco.
- Várias runs podem coexistir (uma por lead), isoladas entre si.

---

## 13. Ciclo de vida da run: pausa, checkpoint e retomada

A run pausa junto com o lead. Antes de encerrar as sessões, o Octryx salva o estado necessário para continuar depois, no mesmo harness ou em outro.

### Estados da run

```mermaid
stateDiagram-v2
    [*] --> ACTIVE
    ACTIVE --> PAUSING: /pause · Ctrl-] p · lead encerrado · guardrail de orçamento
    PAUSING --> PAUSED: checkpoint concluído ou prazo esgotado
    PAUSED --> RESUMING: octryx <harness> --resume
    RESUMING --> ACTIVE
    ACTIVE --> ENDING: /end
    ENDING --> ENDED
    ENDED --> [*]
```

Se o daemon cair, a run é marcada como `PAUSED` (não limpa) na próxima inicialização e recuperada a partir do log.

### Gatilhos

| Gatilho | Pausa | Handoff do lead |
| --- | --- | :-: |
| `/pause` ou `Ctrl-] p` | Graciosa; o lead é encerrado no final | ✓ |
| Lead encerrado normalmente (`/exit`, `Ctrl-D`) | Graciosa para os workers | — |
| Terminal fechado ou lead caiu | Graciosa para os workers, marcada como não limpa | — |
| Guardrail de orçamento da run | Graciosa | ✓ |
| Daemon caiu | Nenhuma; recuperação pelo log | — |
| Kill switch (`octryx stop --all`) | Imediata, sem handoff dos agentes; recuperação pelo log | — |

Quando o processo do lead já terminou, não há como pedir um handoff a ele. Por isso o caminho recomendado para fechar é o `/pause`, que pausa a run e encerra o lead no final.

### Procedimento de pausa graciosa

1. O Core publica `runs.<run>.pausing`, para de despachar novas tasks e retém os eventos não essenciais no inbox.
2. Checks em andamento são cancelados e voltam a rodar na retomada. Uma revisão em andamento termina dentro do prazo ou é descartada e refeita.
3. Para cada sessão, em paralelo:
   1. **Handoff do agente.** Pelo canal da matriz de entrega ([§10](#matriz-de-entrega)), o Core pede que o agente pare num ponto seguro e escreva `.octryx/handoff.md`: o que foi feito, o que falta, decisões pendentes e arquivos em andamento. O lead escreve o handoff da run: plano, tasks e decisões pendentes.
   2. **Espera** o sinal (`handoff_done` ou hook de fim de turno) até `pause.grace_seconds`.
   3. **Snapshot determinístico do worktree**, feito pelo Core e sem depender do agente: índice temporário (`GIT_INDEX_FILE`), `git add -A`, `git write-tree`, `git commit-tree` e `git update-ref refs/octryx/checkpoints/<run>/<task>/<n>`. Isso captura arquivos modificados e novos (respeitando o `.gitignore`), não altera o working tree nem a branch e não dispara o hook `post-commit`.
   4. **Registra o id de sessão nativo do harness**, capturado no spawn ou por hook, para retomar a conversa depois.
   5. **Encerra o processo**: `SIGTERM` no grupo e, após o prazo, `SIGKILL`.
4. O Core grava o manifesto de checkpoint e publica `runs.<run>.paused`.

Enquanto a run está pausada, os relógios dos guardrails de tempo ficam parados.

### Manifesto de checkpoint

Fica no payload do evento `runs.<run>.paused` (portanto derivável do log, pelo princípio 7) e espelhado no diretório de dados da run:

```json
{
  "run_id": "R1",
  "paused_at": "2026-11-20T18:05:00-03:00",
  "reason": "user_pause",
  "clean": true,
  "lead": {
    "profile": "claude",
    "native_session": "…",
    "handoff": "runs/R1/lead-handoff.md"
  },
  "sessions": [
    {
      "agent": "codex-1",
      "profile": "codex",
      "task_id": "TASK-7",
      "round": 2,
      "worktree": "../wt-codex-1",
      "checkpoint_ref": "refs/octryx/checkpoints/R1/TASK-7/3",
      "native_session": "…",
      "handoff": ".octryx/handoff.md",
      "last_state": "Busy"
    }
  ],
  "pending": { "inbox_events": 4, "checks": ["TASK-9"], "reviews": [] },
  "elapsed": { "TASK-7": { "round_minutes": 12, "total_minutes": 38 } }
}
```

### Retomada

```bash
octryx claude --resume [run]     # ou: claude --octryx --resume
```

Sem id, lista as runs pausadas do diretório atual.

1. O Core carrega o estado (log + manifesto) e publica `runs.<run>.resuming`.
2. **Verifica cada worktree** contra o checkpoint. Se algo mudou fora do Octryx, registra a divergência e a inclui no briefing. Nunca sobrescreve.
3. **Sobe o lead.** Usa a retomada nativa da conversa quando o harness oferece (por exemplo `claude --resume <id>`, `codex resume <id>`, `agy --conversation <id>`, a validar na Fase 0); senão, abre uma sessão nova. Nos dois casos, injeta um **briefing**: estado das tasks, handoff, mensagens pendentes e divergências.
4. **Sobe os workers** com a mesma lógica. Sem retomada nativa, a sessão nova recebe `task.json`, `handoff.md`, `feedback.md` e o diff desde `base_ref`.
5. Reentrega o inbox, executa de novo checks e revisões cancelados, retoma os relógios e publica `runs.<run>.resumed`.

O lead pode voltar em **outro harness**: `octryx codex --resume R1` funciona sem retomada nativa, só com o briefing.

### Encerrar a run (`/end`)

Encerra sem intenção de retomar: as sessões são finalizadas com handoff, o Core publica o resumo final com as métricas e a run vai para `ENDED`. Os worktrees e branches ficam para o merge humano. As refs de checkpoint são removidas, a menos que `pause.keep_checkpoints = true`.

---

## 14. Guardrails

Rodam a cada evento. Qualquer um que dispare leva a task para `ESCALATED` ou `BLOCKED`, com notificação e resumo. Os oito primeiros vêm do rascunho original.

| Guardrail | Condição | Ação |
| --- | --- | --- |
| Rodadas | `round > limits.max_rounds` (padrão 3) | ESCALATED |
| Timeout da rodada | Sessão sem atividade ou viva além de `max_minutes` | Encerra a sessão, BLOCKED |
| Tempo total | `now - started_at > max_total_minutes` | ESCALATED |
| Sem progresso | Hash do diff igual ao da rodada anterior | ESCALATED |
| Erro repetido | Mesma assinatura de falha 2 vezes seguidas | ESCALATED |
| Oscilação | Item do veredito contradiz rodada anterior no mesmo `acceptance_ref` e arquivo | ESCALATED |
| Escopo | Arquivo alterado fora de `allowed_paths` | `checks.failed` imediato |
| Veredito inválido | JSON fora do schema 3 vezes | ESCALATED |
| Revisor indisponível | Limite de uso ou falha temporária do revisor por 6 h, com nova tentativa a cada 5 min; a espera não conta nos limites de tempo | ESCALATED |
| **Profundidade causal** | `depth` acima do limite numa cadeia de mensagens | Interrompe a cadeia, notifica o lead e o humano |
| **Taxa de mensagens** | Agente acima de N mensagens por minuto | Throttle; persistindo, pausa a sessão |
| **Orçamento da run** | Tempo, turnos ou custo acima do limite da run | Pausa a run, ESCALATED |

- **Assinatura de falha**: nome do check + primeiras linhas de erro normalizadas (sem números de linha, caminhos temporários e timestamps), em SHA-256.
- **Hash do diff**: SHA-256 de `git diff base..commit` com espaços normalizados. Commit vazio ou idêntico ao anterior é ausência de progresso.
- **Escalonamento** carrega motivo, rodada, último veredito e link do log. A task só volta a rodar por ação do humano, que zera o contador e pode adicionar instrução.

---

## 15. Segurança

O Octryx v1 é um runtime **local, de usuário único no SO**. Ele não é um container, máquina virtual nem serviço multi-tenant, e **não isola** processos do mesmo UID executados fora de sessões gerenciadas. Dentro desse escopo, a v1 aplica defesa em camadas:

| Risco | Medida na v1 |
| --- | --- |
| Agente altera código fora da task | Worktree gerenciado por agente (D29); `allowed_paths` checado no diff; branch própria `octryx/<sessão>`, sem push em `main` |
| Worker atualizando outras branches | `OCTRYX_ALLOWED_REF` + hook `reference-transaction` na fase `prepared` bloqueando `refs/*` fora da branch do worker; sem a variável (humano e checkpoints), o hook não faz nada |
| Agente roda comando destrutivo | Política em camadas (D26): sandbox do harness quando disponível, regras `deny` por sessão e hook `PreToolUse` (`deny` / `ask` com fila humana e timeout em negação / `allow`). Codex recebe o hook quando não há hooks de projeto não revisados (D38) |
| Chamada de ação humana de dentro de sessão | Identificação do processo chamador no Unix socket (D30): `HumanAction` vinda de sessão viva retorna `ERR_FORBIDDEN` (`-32014`) e gera `security.<sessão>.forbidden` |
| Vazamento de credenciais | `env_allow` por perfil; tokens não vão para argumentos nem payloads de evento; varredura determinística antes da revisão (D19) |
| Prompt injection entre agentes | Conteúdo de agente marcado como dado não confiável; notificações injetadas não carregam conteúdo; revisor oneshot só de leitura ancorado no contrato e no diff |
| Lead manipulado | Lead só faz pedidos via MCP; o Core valida contra estado, políticas e guardrails |
| Evento forjado ou abuso de papel | Daemon só em Unix socket local com verificação de UID; token único por sessão no MCP (`OCTRYX_SESSION_TOKEN`); catálogo de tools por papel; `source` preenchido pelo Core |
| Core aprovando por um humano | `send_keys` em diálogo de permissão desconhecido é bloqueado e escalado como `NeedsAttention` (D27) |
| Processos órfãos | Grupo de processos próprio por sessão/check; kill do grupo; `octryx stop --all` |
| Loop de agentes | Guardrails de profundidade causal, taxa de mensagens, rodadas, progresso, repetição, oscilação e tempo |
| Merge não revisado | Merge humano na v1, só de branches com `approved` |
| Dados pessoais em saídas capturadas | Varredura determinística antes de cada entrega (D19); logs de PTY ficam fora do git |
| Arquivos do Octryx no repositório do usuário | `.agents/` só por sessão, em `.git/info/exclude`, sem sobrescrever arquivos existentes e com limpeza na pausa e no encerramento ([D17](#20-registro-de-decisões)) |

### Guardrails por harness (D31)

**M7 (TASK-A7):** Codex e Claude aceitam a instrução de pausa durante Busy; adapters sem essa capacidade aguardam Idle. Após entrega durante Busy, handoff em arquivo é inferido imediatamente; sem arquivo, a pausa só conclui após Idle estável por 3 s.

| Harness | Lead | Worker | Revisor oneshot |
| --- | --- | --- | --- |
| Claude Code | `permissions.deny` + hook `PreToolUse` com política e fila de aprovação | Seatbelt no macOS + guarda de git | `--permission-mode plan`, tools `Read`, `Grep`, `Glob` + Seatbelt |
| Codex | hook `PreToolUse` com `[policy]` + sandbox `-s workspace-write` (`[policy] codex_lead_sandbox`), git dir gravável | hook `PreToolUse` com `[policy]`; Seatbelt envolvendo `-s danger-full-access --ask-for-approval never` + guarda de git | `codex exec -s read-only` + Seatbelt |
| agy | `permissions.deny` (`--settings`) + hook de pré-execução com política | Seatbelt no macOS + guarda de git | `--mode plan` + Seatbelt |
| Kiro | hook `preToolUse` com `[policy]` (deny sai com 2) | Seatbelt no macOS + guarda de git | agente V3 só leitura (tools `read`, `grep`, `glob`) + Seatbelt |
| Cursor / `pty-generic` | nenhuma (só `env_allow`) | Seatbelt no macOS + guarda de git | sem suporte (`oneshot_plan` não implementado) |

Dentro do sandbox do Codex, comandos de shell não alcançam o socket do daemon; a CLI detecta `EPERM`/`EACCES` com `CODEX_SANDBOX` (ou o token de sessão) no ambiente e aponta para as tools MCP. Na pausa, um agente que grava `.octryx/handoff.md` e fica ocioso conta como handoff feito, sem `handoff_done`.

**Limites explícitos do modelo na v1:** processos do mesmo UID fora da árvore de sessão que façam `setsid` + *double-fork* perdendo `sid` e `ppid` antes de chamar o socket só estão cobertos quando a sessão roda no sandbox do SO ([D52](#20-registro-de-decisões)): a marca do kernel é herdada e a ação humana é negada. Continua sendo limite para sessões sem sandbox (`--no-sandbox`, `worker_sandbox = "none"`, SO sem suporte) e para daemon que também roda confinado. Também ficam fora: permissões amplas já concedidas ao harness fora do Octryx, limpeza explícita de `OCTRYX_ALLOWED_REF` fora de sandbox restrito e ausência de cotas de rede, CPU ou gasto em nuvem além dos guardrails configurados. O Seatbelt da EXEC-013 limita escritas no macOS, mas não restringe leitura geral do disco nem rede.

### Identidade e controle de acesso das sessões

Ao subir uma sessão, o Core gera um token (`OCTRYX_SESSION_TOKEN`) e, para workers em worktree gerenciado, define `OCTRYX_ALLOWED_REF`. A config MCP da sessão aponta para `octryx mcp`, que se autentica com o token; o Core associa a chamada ao papel e aplica a tabela de tools ([§10](#tools-mcp-por-papel)). Na Control API sobre Unix socket, cada conexão identifica UID e PID do chamador ([D30](#20-registro-de-decisões)): métodos `HumanAction` são exclusivos de processos fora da árvore de sessões vivas, enquanto `run.pause` e `run.end` aceitam `token` do lead como chamada `Agent` (`pause_run` / `end_run`).

---

## 16. Observabilidade

- **Fluxo ao vivo**: `octryx events tail [--task <id>]`, colorido por tipo.
- **Agente ao vivo**: no terminal do lead, `Ctrl-] N` mostra o worker N; em outro terminal, `octryx attach <agent>` conecta ao PTY da sessão. Sair do attach não mata a sessão.
- **Timeline**: na TUI, eventos, injeções do Core e ações humanas numa linha do tempo única.
- **Replay**: `octryx replay <task>` reconstrói o histórico a partir do log.
- **Logs**: `logs/<run>/<task>/<agent>-round-<n>.log` (saída do PTY), `checks-round-<n>.log` e logs estruturados do daemon (`tracing`, JSON).
- **Métricas por task** (no evento final): rodadas, tempo total, motivo de escalonamento, agente. Permitem comparar harnesses ao longo do tempo.

Os comandos acima são a interface proposta e ainda não existem.

---

## 17. Configuração

TOML, em `octryx.toml` no repositório (com override em `~/.config/octryx/`). Formato proposto:

```toml
[run]
max_concurrent = 2
close_approved_after_minutes = 15
budget_minutes = 180

[guardrails]
max_rounds = 3
max_minutes = 45
max_total_minutes = 120
same_failure_threshold = 2
invalid_verdict_threshold = 3
max_causal_depth = 8
max_messages_per_minute = 20

[ui]
prefix_key = "C-]"          # Ctrl-o conflita nos três harnesses; Ctrl-\ gera SIGQUIT fora do modo raw
open_workers = "none"       # none | window
status_line = true

[pause]
grace_seconds = 120         # prazo para handoff antes de encerrar as sessões
keep_checkpoints = false    # manter refs de checkpoint após /end

[daemon]
idle_shutdown_minutes = 10  # sem runs ativas

[agents.claude]
command = "claude"
adapter = "claude-code"
env_allow = ["HOME", "PATH"]

[agents.codex]
command = "codex"
adapter = "codex"
env_allow = ["HOME", "PATH"]

[agents.agy]
command = "agy"
adapter = "antigravity"
env_allow = ["HOME", "PATH"]

[agents.custom]
command = "minha-cli"
adapter = "pty-generic"     # fallback: tela + MCP, sem integração específica

[roles.reviewer]
profile = "claude"
mode = "oneshot"
read_only = true            # o adapter monta os args só leitura do harness (ver §9) e passa o schema do veredito

[mcp]
wait_for_events_timeout_seconds = 45
server_timeout_seconds = 300
```

O usuário escolhe o lead e os workers por run (na CLI, na TUI ou, no futuro, no app), entre os perfis configurados.

---

## 18. Workspace Rust

| Crate | Responsabilidade | Bibliotecas prováveis |
| --- | --- | --- |
| `octryx-core` | Tipos de domínio, envelope, máquina de estados, guardrails, políticas | `serde`, `schemars`, `ulid`, `thiserror` |
| `octryx-bus` | Trait `EventBus`, implementação embutida, consumers, CAS | `tokio`, `rusqlite` ou `sqlx` |
| `octryx-pty` | Spawn de PTY, emulação de terminal, ring buffers, arbitragem | `portable-pty`, `vt100` ou `alacritty_terminal` |
| `octryx-adapters` | Adapters por harness e `pty-generic` | — |
| `octryx-mcp` | Servidor MCP e shim stdio | `rmcp` |
| `octryx-checks` | Runner de checks, validação de escopo, hashes | `globset` |
| `octryxd` | Daemon, Control API, wiring | `tokio`, `tracing` |
| `octryx-cli` | CLI e TUI | `clap`, `ratatui` |
| `octryx-desktop` | App Tauri (fase posterior) | `tauri`, xterm.js |

---

## 19. Roadmap e critérios de saída

Só se avança de fase depois de validar o critério de saída da anterior.

### Visão geral (atualizada em 2026-12-18)

| Etapa | Situação | Execuções |
| --- | --- | --- |
| Fase 0 — Descoberta | ✅ Concluída | EXEC-001 |
| Fase 1 — Core e bus | ✅ Concluída | EXEC-002 |
| Fase 2 — Sessões visíveis | ✅ Concluída | EXEC-003, 004, 005 |
| Fase 3 — Comunicação reativa | ✅ Concluída | EXEC-006 |
| Fase 4 — Ciclo e pausa (**= v1**) | ✅ Concluída | EXEC-007, 008, 009 |
| Pós-v1 — Codex como lead | ✅ Concluída | EXEC-010 |
| Pós-v1 — Robustez e manutenção | ✅ Concluída | EXEC-011 |
| Pós-v1 — Sandbox de SO nos workers | ✅ Concluída | EXEC-013 |
| Pós-v1 — Kiro CLI e ajustes de Codex e agy | ✅ Concluída | EXEC-014 |
| Pós-v1 — Linux com sandbox Landlock | ✅ Concluída | EXEC-015 |
| Pós-v1 — Harnesses (Cursor, agy, Windows) | ⏳ Planejada | — |
| Pós-v1 — Achados das validações reais | ✅ Concluída | EXEC-012 |
| Fase 5 — App desktop | ⏳ Planejada | — |
| Fase 6 — Extensibilidade | ⏳ Planejada | — |

Detalhes de cada item pós-v1 e a ordem sugerida em [Depois da v1](#depois-da-v1).

### Fase 0 — Descoberta

- Conferir com `--help` e testes reais as flags de `claude`, `codex` e `agy`: modo não interativo, saída estruturada, `--settings`, hooks, `notify`, `queue`, `acp`, `app-server`.
- Para cada harness: como injetar MCP, hooks e slash commands **por sessão**, sem tocar a config global; como capturar o id de sessão nativo; como retomar uma conversa.
- Medir o timeout de tool MCP de cada harness.
- Spike: spawn de uma CLI num PTY em Rust, leitura da tela, injeção de texto.

**Saída:** documento com a matriz de capacidades por harness (spawn, injeção por sessão, estado, entrega, MCP, retomada) e o spike de PTY funcionando com os três harnesses.

**✅ Concluída** na [EXEC-001](plans/executions/001-fase-0-descoberta/status.yml), 7/7 tarefas aprovadas. Entregas: [matriz de capacidades](research/harness-capability-matrix.md), relatórios por harness em [`docs/research/`](research/), probes reproduzíveis em `spikes/harness-probes/` e os spikes `pty-probe` e `mini-mux` em `spikes/pty-lab/`.

### Fase 1 — Core e bus

- Workspace Cargo, tipos de domínio, schemas gerados.
- Bus embutido com SQLite: publish, consumers duráveis, ack, redelivery, dedup, CAS.
- Máquina de estados e CLI mínima (`init`, `task create`, `events tail`).

**Saída:** testes unitários da máquina de estados; transição inválida rejeitada; evento duplicado ignorado; consumer sem ack recebe redelivery; daemon reiniciado retoma do log.

**✅ Concluída** na [EXEC-002](plans/executions/002-fase-1-core-bus/status.yml), 8/8 tarefas aprovadas, 39 testes. Crates `octryx-core`, `octryx-bus`, `octryxd` e `octryx-cli` em `crates/`; detalhes no [relatório da Fase 1](reports/fase-1-core-bus.md).

### Fase 2 — Sessões visíveis

- Session manager com PTY, ring buffers, logs por rodada, `attach`.
- Launcher `octryx <harness>` com passthrough, tecla de prefixo e troca da sessão visível; `octryx shell-init`.
- Adapters `pty-generic`, `claude-code`, `codex`, `antigravity` com detecção de estado.
- Worktree por agente, `env_allow`, kill de grupo.
- Pendências da Fase 1: transições extras para `CANCELLED` (D21), eventos `requests.*` com `causation_id` nas transições (D22), `octryx init` gerando `octryx.toml` (D23).
- Registro de sessões (D25): eventos `agents.<id>.*`, projeção `sessions` e `octryx sessions`.
- Abertura automática de janela (modo C) para ao menos um terminal.

**Saída:** `claude --octryx` abre o Claude com aparência normal; três sessões de harnesses diferentes visíveis pela troca com `Ctrl-]` e por `attach`; estado `Idle` / `Busy` / `NeedsAttention` detectado corretamente em cenário roteirizado; sessão encerrada sem processos órfãos.

**✅ Funcional** na [EXEC-004](plans/executions/004-fase-2b-integracao/status.yml) (launcher real com Claude, Codex e `agy`); pendências encontradas nos testes com harness real (modais de inicialização, `octryx mcp`, ambiente das sessões) fechadas na EXEC-005, junto com a primeira versão da política de comandos (D26, D27).

### Fase 3 — Comunicação reativa

- MCP edge com shim e token por sessão.
- Slash commands (`/dispatch`, `/ask`, `/status`) injetados por sessão em cada harness.
- Inbox, `send` / `ask` / `reply` / `wait_for_events`.
- Entrega por injeção, carona e hooks; arbitragem de input; take over.
- Guardrails de profundidade causal e taxa.
- Worktrees gerenciados pelo daemon (D29) e servidor MCP próprio (D28).
- Pendências da EXEC-005: regras `Edit(...)` no Claude, limpeza da confiança gravada na config global (D27), testes reais com config do Codex isolada.

**Saída:** `/dispatch` no lead cria uma task válida e sobe o worker; cenário E2E em que um worker faz `ask` ao lead, o lead é acordado por injeção, responde com `reply` e o worker continua; worker não consegue chamar tools de lead; cadeia de mensagens em loop é interrompida pelo guardrail.

**✅ Concluída** na [EXEC-006](plans/executions/006-fase-3-comunicacao/status.yml), 7/7 tarefas: um Claude lead e um `agy` worker reais conversando pelo Octryx (`spawn_agent`, `ask`, injeção no lead, `reply`). Pendências (liberar as tools do Octryx no `agy`, `OCTRYX_DATA_DIR` no MCP do Codex) seguem para a Fase 4.

### Fase 4 — Ciclo de execução e revisão

Dividida em duas execuções: **4a** (EXEC-007), o ciclo commit → checks → revisão oneshot → aprovação ou ajustes, com guardrails, notificação e kill switch; **4b** (EXEC-008), pausa graciosa, checkpoint, retomada e `/end`.

- Hook `post-commit`, checks runner, validação de escopo.
- Reviewer oneshot com validação do veredito.
- Guardrails restantes, notificação desktop, kill switch.
- Pausa graciosa, snapshot de worktree, manifesto, retomada (nativa e por briefing), `/end`.

**Saída:** E2E com agente fake: `created → submitted → checks.failed → changes_requested → submitted → checks.passed → approved`; E2E que estoura `max_rounds` e termina em `ESCALATED` com notificação; worker não consegue publicar `approved`; nenhum loop de polling no código; run pausada no meio de uma rodada é retomada (inclusive com o lead em outro harness) sem perder alterações do worktree nem mensagens do inbox; daemon morto durante a run recupera o estado a partir do log.

**Fim da Fase 4 = v1.**

**✅ Concluída** em duas execuções: [EXEC-007](plans/executions/007-fase-4a-ciclo/status.yml) (ciclo real com worker Codex e revisor Claude chegando a `APPROVED`) e [EXEC-008](plans/executions/008-fase-4b-pausa/status.yml) (run real pausada no meio da rodada e retomada com o lead no `agy`, até `APPROVED`; recuperação depois de `kill -9` no daemon). Também na EXEC-008: worker criado só com `task_id` recebe um briefing padrão, e o daemon detecta a entrega por commit quando o sandbox do harness impede o hook de alcançar o socket. Endurecimento de segurança e lacunas finais da v1 ficam com a EXEC-009 ([relatório](reports/fase-4b-pausa.md)).

### Depois da v1

A v1 terminou na EXEC-009. O que veio e o que falta depois dela, em trilhas. Cada trilha vira uma ou mais execuções.

#### ✅ Codex como lead (EXEC-010)

Sandbox `workspace-write` do Codex também no lead (`[policy] codex_lead_sandbox`), tools MCP do Octryx sem pedido de aprovação no Codex, mensagem clara da CLI dentro do sandbox, instrução de pausa do `core` tratada como instrução do runtime e entregue **durante o turno** em Codex e Claude, pausa que não depende de `handoff_done`. Validado com Codex real (0.174.0): pausa com o lead ocupado em 6 s de 90. Detalhes no [relatório](reports/exec-010-codex-lead.md) e em D31.

#### ✅ Robustez e manutenção (EXEC-011)

Concluída em 2026-12-18. Relatório em [`reports/exec-011-robustez.md`](reports/exec-011-robustez.md).

- Harnesses revalidados e versões testadas atualizadas: Codex 0.177.4, Claude Code 2.1.348, `agy` 1.6.0. O `agy` passou a receber a pausa durante o turno.
- Humano reabre task `ESCALATED`/`BLOCKED` (`octryx task resume`, D32). O lead continua a task com um novo worker no mesmo worktree (D33).
- Confiança de pasta limpa na subida do daemon depois de queda (D32).
- Pausa e retomada reais repetíveis: `scripts/real/pause-resume.sh` (3/3 com Codex).
- Driver de validação real versionado em `scripts/real/`.
- Intermitentes corrigidos, build sem warnings, `octryx-ping` removida, testes sem daemons órfãos (`octryx status` traz o `pid`).

#### ✅ Achados das validações reais (EXEC-012)

Concluída em 2026-12-18. Relatório em [`reports/exec-012-achados.md`](reports/exec-012-achados.md).

- **Hook quebrado:** o Codex com `Blocked by hook` ou `Hook failed` na tela gera `agents.<id>.hook_failure`, `warning` em `octryx sessions`, notificação e aviso ao lead, sem mudar o estado da sessão.
- **`octryx doctor`:** diagnóstico só leitura de harnesses, hooks globais, binários duplicados no PATH, `[notify]`, socket, `data_dir`, daemon e confiança pendente. Na máquina real, apontou o `rtk` antigo da EXEC-010.
- **Confiança por run (D34):** o modal de confiança aparece uma vez por run, não a cada retomada; a confiança sai no `end`. Validado com Codex real.
- **`status` com `run_id`.**

Ficam para depois:
- medir a tela de hook quebrado no Claude Code e no `agy`;
- ~~o worker Codex commitar dentro do próprio sandbox~~: resolvido na EXEC-013, com o Codex sem o seatbelt próprio dentro do perfil do Octryx;
- pausa no ocioso esperando a janela de 2 s de entrada humana: aceitável, documentar se virar dúvida.

#### Sandbox de SO nos workers

Concluído na EXEC-013: no macOS, workers de qualquer adapter, revisor oneshot e checks rodam sob `sandbox-exec`. Workers escrevem no próprio worktree e na branch permitida; checks escrevem no worktree e em temporários; o revisor escreve em temporários e nas pastas de estado do adapter, sem gravar no worktree. `worker_sandbox` (`auto`, `os`, `none`) configura a aplicação, e `sandbox_writable` libera estado adicional por perfil. O sandbox não limita rede, CPU, leitura geral do disco ou gasto em nuvem. Validado com os quatro harnesses reais ([relatório](reports/exec-013-sandbox.md)).

Achados da validação que ficam para depois:
- ~~**`agy` sem as tools MCP do Octryx**~~: resolvido na EXEC-014. O agy registra o servidor do plugin como `octryx_octryx`, e as skills passaram a dizer esse nome.
- **`agy` e o próprio sandbox de terminal:** a chave `enableTerminalSandbox` no `--settings` não é respeitada pelo agy 1.6.1. O primeiro comando falha em `chmod ~/.gemini/sandbox/profiles` e ele repete no modo de bypass, ainda dentro do perfil do Octryx. Não há forma suportada medida de desligar (EXEC-014); liberar `~/.gemini/sandbox` deixaria o worker alterar os perfis do sandbox do próprio agy. Desde a v0.1.6 (D42), o worker é instruído a usar `BypassSandbox: true` desde o primeiro comando.
- **Cursor (`cursor-agent` como `agent-host`) e entrada pelo daemon:** numa pasta nova, a TUI não aceita a entrada enviada pelo attach sem terminal, com ou sem sandbox. O modo `-p` funciona sob o perfil. Entra no adapter próprio do Cursor.

#### Kiro CLI

Concluído na EXEC-014: adapter `kiro` para lead, worker e revisor, com `[policy]` pelo hook `preToolUse`, estado pelos hooks, MCP por sessão, sandbox de SO, ciclo até `APPROVED` e pausa e retomada nativa, validados com o Kiro CLI 3.8.2 real ([relatório](reports/exec-014-kiro.md)).

Fica para depois:
- **`[policy]` no Codex:** os hooks de projeto do Codex 0.179 só rodam com aprovação gravada na config global (`[hooks.state]`). Rever quando o Codex aceitar hooks por sessão.
- **Pausa do Kiro:** o Kiro demora para encerrar o turno depois da instrução de pausa (48 s medidos, dentro do `grace_seconds`).

#### Harnesses

- **Adapter próprio do Cursor** (`cursor-agent`), no lugar do `pty-generic`: estado confiável, guardrails e entrega da pausa durante o turno.
- ~~**`agy`:** entrega da pausa durante o turno.~~ Feito na L1 da EXEC-011: o agy 1.6.0 aceita entrada durante o turno.
- **Windows / ConPTY.**

#### Fase 5 — App desktop

App Tauri sobre a Control API: terminais (xterm.js) lado a lado, timeline, grafo de tasks, fila de aprovações, take over. Grande demais para uma execução; divisão sugerida:

1. **5a — Control API pronta para a UI:** assinatura de eventos para o app, identificação do app como cliente humano (D30), métodos que hoje só a CLI usa.
2. **5b — Terminais e sessões:** lista de sessões, terminais lado a lado, attach e take over.
3. **5c — Visão da run:** timeline, grafo de tasks, fila de aprovações, pausa, retomada e fim.

#### Fase 6 — Extensibilidade

Adapters de protocolo estruturado (ACP, app-server), workflows configuráveis além do ciclo execução → checks → revisão, plugins de integração (boards, notificações) e merge automático opcional das branches dos workers.

#### Ordem sugerida

1. ~~**Robustez e manutenção** (EXEC-011)~~ ✅
2. ~~**Achados das validações reais** (EXEC-012)~~ ✅
3. ~~**Sandbox de SO nos workers** (EXEC-013)~~ ✅
4. ~~**Kiro CLI e ajustes de Codex e agy** (EXEC-014)~~ ✅
5. ~~**Linux com sandbox Landlock** (EXEC-015)~~ ✅; falta validar os harnesses reais numa máquina Linux.
6. **Fase 5 — App desktop**, em 5a → 5b → 5c.
7. **Harnesses** e **Fase 6** conforme a necessidade de uso.

---

## 20. Registro de decisões

| # | Decisão | Motivo | Alternativa descartada |
| --- | --- | --- | --- |
| D1 | **Rust** como linguagem | Controle de processos e PTY, binário único, concorrência segura, integração natural com Tauri | Go (stack do rascunho original) |
| D2 | **Bus embutido** (tokio + SQLite) atrás de uma trait | Binário único e leve, sem processo externo; mantém as garantias do JetStream | NATS JetStream (pode virar backend opcional) |
| D3 | **Separação Lead / Core** | Lead LLM flexível e escolhido pelo usuário; estado e segurança em código determinístico | Orquestrador só determinístico, ou só LLM |
| D4 | **MCP como interface dos agentes** | Os três harnesses suportam MCP; dá comunicação agnóstica sem ler tela | Comunicação só via PTY |
| D5 | **Modos `interactive` e `oneshot`** | Terminal visível e reativo para quem executa; revisão isolada e barata | Só headless por rodada |
| D6 | **Terminal visível** para lead e workers | Humano no controle; observação e take over | Execução só em background |
| D7 | **Ciclo execução → checks → revisão** como workflow da v1 | Critérios de aceite prontos e testáveis | Planejamento dinâmico livre |
| D8 | **CLI/TUI na v1, Tauri depois** | Valida o núcleo antes da UI | UI desde o início |
| D9 | **TOML** para configuração | Padrão no ecossistema Rust | YAML |
| D10 | **Tipos Rust como fonte dos schemas** | Uma única fonte da verdade; schemas gerados e versionados | Schemas escritos à mão |
| D11 | **Entrada por wrapper** `octryx <harness>`, com `claude --octryx` via função de shell | O usuário fica no harness que conhece; ser dono do PTY do lead permite acordá-lo | Plugin ou MCP instalado no harness (lead não seria acordável) |
| D12 | **Duas camadas de comandos**: slash commands nativos (via LLM) e tecla de prefixo (determinística) | Linguagem natural para delegar; ações de controle instantâneas e iguais em qualquer harness | Só slash commands |
| D13 | **Workers visíveis por troca no mesmo terminal e `attach`**, janela automática opcional | Baixo custo na v1; lado a lado fica para o Tauri | Implementar split de painéis na v1 |
| D14 | **Run pausa junto com o lead**, com handoff, snapshot do worktree e retomada | Nada roda sem supervisão; retomada sem perda, inclusive em outro harness | Workers continuarem sem o lead |
| D15 | **Tecla de prefixo padrão `Ctrl-]`** | `Ctrl-o` conflita nos três harnesses (transcript no Claude, copiar no Codex, expandir no `agy`); `Ctrl-\` gera `SIGQUIT` fora do modo raw; `Ctrl-]` está livre e não gera sinal | `Ctrl-o`, `Ctrl-\` |
| D16 | **Adapters híbridos por harness**: a fonte de estado mais confiável de cada um (hooks no Claude Code e no `agy`, `OSC 7501` no Codex), com leitura de tela só como fallback ou onde não há alternativa | Usa o que cada harness oferece de verdade, medido na Fase 0 | Leitura de tela uniforme para todos |
| D17 | **`agy` como lead no repositório principal**: o launcher cria `.agents/hooks.json` e `.agents/plugins/octryx/` só durante a sessão, registrados em `.git/info/exclude`, com marcador do Octryx e limpeza na pausa, no encerramento e na próxima inicialização após uma queda. Se já existir um arquivo do usuário no mesmo caminho, nada é sobrescrito: o adapter avisa e usa leitura de tela para o que faltar | O `agy` não aceita hooks nem MCP por flag; isso preserva os arquivos do usuário e mantém o repositório limpo | Exigir ACP para o lead `agy`; sobrescrever ou mesclar arquivos do usuário |
| D18 | **Protocolos estruturados (ACP, app-server) como backend opcional na Fase 6** | Eliminam a leitura de tela, mas removem a TUI nativa, que é requisito da v1 (D6) | ACP como protocolo único na v1 |
| D19 | **Varredura de segredos e dados pessoais como check padrão** de todo workflow | Barrar vazamentos antes do commit, sem gastar token (princípio 4) | Confiar só na revisão |
| D20 | **Ids sem ponto**; subject `tasks.<id>.*` só para transições; prefixo `advisories.*` | Ids viram tokens de subject; a projeção precisa ser estrita para o event sourcing ser confiável | Ids livres; projeção que ignora tipos desconhecidos |
| D21 | **Cancelar a partir de `ASSIGNED`, `CHANGES_REQUESTED`, `BLOCKED` e `ESCALATED`** | Faltava um jeito de desistir de uma task parada ou escalada | Manter só `CREATED` e `IN_PROGRESS`; permitir cancelar durante checks e revisão |
| D22 | **`source` distingue quem pediu de quem decidiu**: pedidos em `requests.*` com o solicitante, transições com o ator autorizado e `causation_id` para o pedido | Auditoria completa sem ambiguidade (surgiu na revisão da Fase 1) | `source` sempre igual ao solicitante |
| D23 | **`data_dir` criado implicitamente pelo daemon; `octryx init` só gera o `octryx.toml` do repositório** (Fase 2) | Separar estado do runtime (por usuário) de configuração do projeto (versionada) | `octryx init` obrigatório antes de usar |
| D24 | **Socket da Control API validado contra o limite do sistema** (103 bytes no macOS) com erro explicativo | Diagnóstico claro em vez de "daemon não está rodando" | Socket em caminho fixo fora do `data_dir` |
| D25 | **Registro de cada sessão de agente** ([§9](#registro-de-sessões)): configuração, ids nativos, linha do tempo de estados e métricas, derivados do log | Retomada, auditoria e comparação de harnesses e modelos com dados (surgiu ao comparar Grok 4.7 e Gemini na EXEC-003) | Depender só dos logs brutos do PTY |
| D26 | **Política de comandos em camadas**: sandbox do harness quando existir; listas de negação por sessão (`--settings` no Claude Code e no `agy`, `-s` no Codex); hooks de pré-execução (`PreToolUse`) consultando o Core, que decide `allow`, `deny` ou `ask` pela seção `[policy]`; guarda de git nos worktrees gerenciados (Fase 4). Sem o daemon, o hook não bloqueia e as listas estáticas seguem valendo | Autonomia sem aprovar cada comando e sem liberar operações destrutivas; só o ambíguo chega ao humano (surgiu ao rodar workers com auto-aprovação na EXEC-004) | Aprovar tudo manualmente; auto-aprovação total sem limites |
| D27 | **Modais de inicialização tratados pelo adapter com regra determinística**: "confiar nesta pasta?" é aceito automaticamente só em worktree gerenciado pelo Octryx (ou em pasta listada em `[policy] trusted_workdirs`); "atualização disponível" é sempre pulado; anúncios são dispensados; o resto vira `NeedsAttention`. Cada resposta automática gera `agents.<id>.startup_dialog`, com limite por sessão | Workers em worktrees novos não podem travar no primeiro diálogo, e confiar em pasta arbitrária continua sendo decisão humana (surgiu nos testes com harness real da EXEC-004) | Sempre escalar para o humano; aceitar qualquer pasta |
| D28 | **Servidor MCP (`octryx mcp`) implementado direto em JSON-RPC sobre stdio**, sem o crate `rmcp`: o shim fala MCP com o harness e repassa cada tool ao daemon pela Control API, autenticado pelo token da sessão; o daemon aplica o catálogo de tools por papel | O protocolo stdio do MCP é pequeno (`initialize`, `tools/list`, `tools/call`); evita depender de uma API que muda rápido e mantém a autorização no Core | `rmcp`; servidor MCP dentro do daemon |
| D29 | **Worktrees gerenciados pelo daemon** a partir da Fase 3: `spawn_agent` cria `git worktree` + branch `octryx/<sessão>` em `<data_dir>/worktrees/`, com `managed_worktree: true`; o worktree fica para o merge humano depois da sessão | O `/dispatch` precisa de um lugar isolado para o worker, e é o worktree gerenciado que habilita a confiança automática (D27) | Worker no checkout do lead |
| D30 | **Identificação do processo que chama na Control API**: em cada conexão ao Unix socket, o daemon lê UID e PID do peer (`LocalPeerPid` no macOS, `PeerCredentials` no Linux), recusa UID diferente e considera o chamador dentro de uma sessão se `getsid(pid)` ou algum ancestral na cadeia de `ppid` (até 64 níveis via `ps` com timeout) pertencer a uma sessão viva. Métodos são classificados em `Public`, `Agent`, `HumanRead` e `HumanAction`; chamadas `HumanAction` de dentro de sessão retornam `ERR_FORBIDDEN` (`-32014`) e geram evento de auditoria `security.<sessão>.forbidden` | Impede que processos dentro de uma sessão executem ações humanas pela CLI sem precisar de credencial humana separada (EXEC-009) | Token secreto separado para a CLI humana; confiar apenas em variáveis de ambiente removíveis pelo agente |
| D31 | **Sandbox do lead Codex e pausa sem `handoff_done`** (EXEC-010): (M1) `[policy] codex_lead_sandbox` (`workspace-write` padrão, `read-only`, `none`) faz o lead Codex subir com `-s <modo>`; com `workspace-write`, o diretório git entra em `sandbox_workspace_write.writable_roots`, para o lead commitar e fazer merge. Flag de sandbox explícita em `extra_args` (`-s`, `--sandbox`, `--full-auto`, `--dangerously-bypass-approvals-and-sandbox`) nunca é sobrescrita; o worker não muda. Rede segue o padrão do Codex e é liberada via `-c sandbox_workspace_write.network_access=true`. (M2) Agente que grava `.octryx/handoff.md` durante a pausa e fica ocioso (por hook, OSC, tela ou silêncio, inclusive com o `notify` chegando numa sessão já ociosa) conta como handoff feito, e a mensagem de pausa diz para gravar o arquivo e encerrar o turno se a tool não existir. (M3) Com `EPERM`/`EACCES` no socket e `CODEX_SANDBOX` ou o token de sessão no ambiente, a CLI sai com erro que aponta para as tools MCP. (M4) Lead e worker passam `-c mcp_servers.octryx.default_tools_approval_mode="approve"` para evitar pedidos de aprovação por chamada às tools MCP do Octryx; é seguro porque o daemon recusa ações humanas vindas de dentro de uma sessão, e o usuário pode sobrescrever a chave em `extra_args`. (M5) Mensagens de `core` são instruções do runtime, marcadas como `runtime_instruction`; agentes não conseguem forjar essa origem. Mensagens de outros agentes continuam sendo dados não confiáveis, e a injeção no PTY inclui a instrução completa do core. (M6) Depois da entrega da instrução de pausa, a primeira transição Busy→Idle conclui a sessão com `handoff: null` se não houver arquivo de handoff; com arquivo, vale a inferência existente. (EXEC-014) O Codex segue sem `[policy]` por hook: hooks de projeto do Codex 0.179 só rodam com um `trusted_hash` gravado em `[hooks.state]` da config global, e o hash não é reproduzível por interface documentada. No worker dentro do Seatbelt, o Octryx passa `--ask-for-approval never`, preservando `-a`, `--ask-for-approval` ou `-c approval_policy=...` explícitos | O Codex não tem hook de pré-execução, então o `[policy]` nunca o alcança e o lead rodava sem nenhuma proteção; a pausa esperava o `grace_seconds` inteiro com o Codex; e a CLI dentro do sandbox falhava com um erro de permissão sem explicação | Aplicar o sandbox também com `extra_args` do usuário (sobrescreve a escolha dele); `read-only` como padrão (o lead não commitaria); exigir `handoff_done` na pausa |
| D32 | **Retomada humana e recuperação de confiança (EXEC-011):** `task.resume` é `HumanAction`, aceita somente `ESCALATED`/`BLOCKED`, registra pedido e transição com ator humano e abre nova época de guardrails. Entradas de confiança que o Octryx criou são registradas duravelmente no `data_dir`, esquecidas no fim normal ou recuperadas na inicialização após queda; falhas mantêm o registro para outra tentativa | Uma task travada precisava de reabertura auditável, e `kill -9` podia deixar confiança de pasta gravada para sempre nas configurações globais | Retomar por mudança manual do estado; depender do cleanup de sessão em memória |
| D33 | **Reatribuição de worker após retomada (EXEC-011):** `agent.spawn` pode reatribuir task `IN_PROGRESS` quando o responsável anterior não está vivo, publicando `tasks.<id>.reassigned` com `{from, to}` e auditando `requests.task.assign`. Reutiliza o worktree gerenciado anterior quando ainda existe; a reatribuição mantém a época atual. Responsável vivo bloqueia outro spawn | Guardrail pode encerrar o worker durante uma época e deixar a task reaberta sem agente para continuar | Criar uma task nova ou reiniciar a task e descartar o worktree existente |
| D34 | **Confiança de pasta dura pela run (EXEC-012):** entradas que uma sessão de run criou ficam na configuração e no registro durável durante `PAUSING`/`PAUSED`, inclusive na retomada e após restart do daemon; `run.end` as remove. Sessões fora de run e saídas espontâneas durante run `ACTIVE` mantêm o cleanup no fim da sessão. Registros legados sem `run_id` seguem a recuperação D32 | Evita repetir o modal de confiança a cada retomada sem deixar a confiança global após o fim da run | Esquecer no fim de cada sessão ou manter confiança sem prazo |
| D35 | **Sandbox de SO do ciclo (EXEC-013):** no macOS, `worker_sandbox=auto` (padrão) ou `os` envolve workers, revisor oneshot e checks com `sandbox-exec`. O worker escreve no worktree e na própria branch; checks escrevem no worktree e nos temporários; o revisor escreve em temporários e nas pastas de estado do adapter, sem escrita no worktree. `sandbox_writable` acrescenta raízes por perfil; `none` mantém o comportamento sem Seatbelt. Git recebe `gc.auto=0` e `maintenance.auto=false` por configuração de ambiente acrescentada após as entradas existentes. O Worker libera apenas o literal `.git/packed-refs.lock`, que o Git 2.44 abre na transação de ref; `.git/packed-refs` continua protegido e não pode ser substituído por rename. Um worker pode deixar um lock órfão e travar operações de ref até alguém removê-lo, mas não pode mover refs por esse caminho. O gitdir comum é negado por inteiro e só o conjunto da própria branch é reaberto, mesmo quando o repositório está sob uma raiz gravável genérica (`/tmp`). O seatbelt não aninha: `Adapter::adapt_plan_for_os_sandbox` desliga o sandbox do próprio harness dentro do perfil (Codex com `-s danger-full-access`, agy com `enableTerminalSandbox: false`), e o daemon resolve o programa para caminho absoluto antes de embrulhá-lo. Em outros sistemas, `auto` segue sem sandbox. | Isolar workers, revisor e checks contra escrita fora das raízes definidas sem quebrar o ciclo | Depender apenas do sandbox do harness, da política por regex ou da guarda de Git |
| D36 | **Adapter Kiro CLI V3 (EXEC-014):** os agentes da sessão (lead, worker e revisor) são gravados no formato nativo da V3 (`permissions.rules`, sem `allowedTools`), que o Kiro 3.8.2 carrega sem reescrever: com o worktree só leitura, o formato legado faz o revisor sair com "needs upgrading"; `--agent-engine v3` evita o modal de migração e `--trust-workspace` vale só para o lançamento. Hooks normalizam `agentSpawn`, `userPromptSubmit`, `preToolUse`, `postToolUse` e `stop` para nomes canônicos; o revisor oneshot usa agente separado só de leitura e extrai o primeiro objeto JSON da saída textual. O agente fica em `.kiro/agents/octryx-<papel>.json` no worktree e é removido ao encerrar, sem escrita em `~/.kiro/`. O nome é por papel porque, na retomada (`--resume-id`), o Kiro usa o agente gravado na conversa e ignora `--agent`; sem o arquivo, cai no agente padrão, sem hooks nem MCP. Antes de retomar, o daemon espera 3 s e depois o lease `~/.kiro/session-leases/<id>.lease` (só leitura, até 90 s), porque o Kiro recusa retomar enquanto o processo anterior ainda segura a conversa (`Adapter::native_resume_lease`). O hook `agentSpawn` chega depois do primeiro prompt e não muda o estado. Codex no Seatbelt usa `--ask-for-approval never` para não esperar interação humana; flags explícitas do usuário prevalecem. | Integrar Kiro sem alterar configuração global e evitar workers Codex parados na fila de aprovação | Agente Kiro global; usar formato legado V2; aguardar aprovação Codex sem humano |
| D37 | **Sandbox Landlock no Linux (EXEC-015):** workers, revisor oneshot e checks rodam por `octryx-sandbox --rules <json> -- <programa>`, instalado ao lado do `octryxd`. As regras (`LandlockRules`: `read`, `write_dirs`, `write_files`) saem do mesmo `SandboxSpec` do Seatbelt e ficam em `data_dir/sandbox/<tag>.json` (0600). Landlock só permite: cada negação vira cobertura (libera os irmãos do caminho negado, como existem no início da sessão); o gitdir comum é negado no worker com git gerenciado e só objetos, metadados do worktree e a pasta de refs da branch são reabertos, criadas antes. Exige ABI 2 (kernel 5.19+); `auto` sem ABI ou sem lançador segue sem sandbox com motivo, `os` recusa; o lançador falha fechado (saída 70). O ajuste dos harnesses que têm sandbox próprio (D35) vale também no Linux | Mesmo modelo de proteção do macOS sem depender de namespaces nem de privilégios: Landlock funciona sem root e dentro de containers comuns | bubblewrap (exige user namespaces, bloqueados em muitos containers); só documentar o risco. Limites aceitos: regex do perfil SBPL não tem equivalente; liberação de refs por pasta (`octryx/*` inteiro; branch sem `/` abre `refs/heads`); sem novas entradas de topo em pastas com caminho negado; `packed-refs.lock` negado (o Git avisa, o commit passa); o compartilhamento de pastas do Docker Desktop (`fakeowner`) não funciona com Landlock |
| D38 | **Hook de política do Codex 0.179 (EXEC-016):** sessões lead e worker recebem `hooks.PreToolUse` via `-c` e `--dangerously-bypass-hook-trust` somente quando o Octryx injeta o hook e não encontra hooks de projeto (`.codex/hooks.json` ou `hooks` em `.codex/config.toml`). Se hooks de projeto existem, `[policy]` não é aplicado nesta sessão e o aviso fica no plano. `extra_args` explícitos prevalecem. O revisor oneshot permanece `read-only` sem hook nem bypass. A flag do Codex confia todos os hooks habilitados, por isso a guarda evita confiar código de projeto não revisado | A medição real confirmou que um hook CLI inline sem confiança persistida é ignorado e que o bypass o faz executar; hooks de projeto poderiam receber o mesmo bypass | Confiar automaticamente em hooks de projeto; depender apenas da política Codex sem informar que ela não se aplica |
| D39 | **Leitura de `~/.claude` nas sessões Claude (v0.1.4):** a regra `Read(~/.claude/**)` deu lugar a regras estáticas para os itens conhecidos e a um guarda de leitura local (`octryx hook claude-code ReadGuard`, `onFailure: "block"`), que libera só a memória do próprio projeto e os `tool-results` da própria sessão. Menções `@arquivo` passam pela tool Read (`CLAUDE_CODE_DISABLE_FILE_MENTIONS=1`). Toda escrita em `~/.claude` continua negada | No Claude Code, deny vence allow e é avaliado antes dos hooks, então a regra ampla não admite exceção e deixava a sessão sem ler a própria memória e os próprios resultados longos | Allow específico ou `Read(!...)` (não reabrem); redirecionar a leitura pelo hook (o deny vem antes); só remover a regra; guarda dependente do daemon |
| D40 | **`base_ref` explícito define a origem do worktree (v0.1.4):** o Core registra no contrato se `base_ref` veio no pedido (`base_ref_explicit`). Explícito, o worktree parte desse commit, resolvido antes de criar branch ou pasta e sem `git fetch`; omitido, parte do `HEAD` do lead e `main` segue só como base dos diffs. Contratos gravados antes contam como omitido | O campo era aceito e ignorado na criação do worktree; `main` por omissão não pode mudar a origem de quem nunca pediu isso | `base_ref` opcional no contrato (os já gravados trazem `main` mesmo quando omitido); buscar a referência no remoto |
| D41 | **Diffs partem do commit de origem do worktree (v0.1.5):** `tasks.<id>.assigned` e `reassigned` levam `base_commit` quando o Octryx cria o worktree, e a projeção o guarda em `TaskState`. Checks, revisão, briefing de retomada e `.octryx/task.json` usam esse commit no lugar de `base_ref`. O contrato gravado não muda. Sem o campo (tasks antigas ou worktree de terceiros), vale `base_ref`. Substitui a parte do D40 que mantinha `main` como base dos diffs | `main` por omissão falhava onde não existe e acusava trabalho do lead onde existe; `HEAD` era resolvido no worktree do worker e dava diff vazio | Exigir `base_ref` sempre; detectar a branch padrão do remoto; `git merge-base` a cada rodada |
| D42 | **Esperas não perdem a entrega (v0.1.6):** worker agy no sandbox de SO usa `BypassSandbox: true` desde o primeiro comando; limite de uso ou indisponibilidade do revisor não conta como veredito inválido; o Core espera e tenta de novo por até 6 h, sem encerrar o worker nem gastar os limites da task. `task.resume` refaz só a revisão (`review_resumed`, ator humano) se a escalada veio do revisor, os checks passaram no commit entregue e o worktree está igual a ele. `REVIEWING` passa a aceitar `CANCELLED`. Sessão parada em `NeedsAttention` por 10 s, ou muda por 120 s depois de um pedido de arquivo permitido, gera aviso ao humano e ao lead; o Octryx nunca responde ao pedido | Um limite de uso derrubava trabalho pronto e aprovado nos checks, e um pedido de permissão do próprio harness parava o worker sem ninguém saber | Trocar de revisor sozinho; tentar para sempre; responder ao pedido no lugar do humano; liberar a leitura das pastas do harness pelo shell |
| D43 | **Política protegida contra o agente (v0.1.7):** `octryx hook` nega o uso de tool em qualquer erro, no formato de cada harness; prazos em ordem fixa: aprovação < CLI (`--deadline-secs`, +10 s) < harness (+20 s). O `octryx.toml` do worktree do worker nunca é lido. `[policy]`, `[notify]`, `[agents]` e `[roles]` ficam em `<data_dir>/runs/<run>/config.toml` (0600) desde o início da run; as demais seções seguem lidas ao vivo. Mudança gera `runs.<run>.policy_changed` uma vez por conteúdo; `policy.apply` é ação humana (D30) e vale para sessões abertas depois. | O worker podia trocar a própria política e os comandos que o daemon executa fora do sandbox | Tornar o arquivo só leitura no worktree (quebra checkout e merge); aplicar mudanças ao vivo; liberar o comando sem daemon |
| D44 | **Ciclo sem rodada perdida (v0.1.7):** `reassigned` reinicia o prazo da rodada, não o total; entrega repetida responde `already_received`; commit igual a `base_commit` é recusado antes da transição; worker ocioso por 120 s com task `IN_PROGRESS` gera mensagem ao lead; o revisor recebe o resultado de `checks.passed` do mesmo commit, limitado e delimitado como dado. | Rodadas gastas sem trabalho novo e worker parado sem ninguém saber | Abrir época nova ao trocar de worker; tratar toda entrega repetida como erro; avisar o humano em vez do lead |
| D45 | **Falha de infraestrutura não é falha do worker (v0.1.7):** erro do executor de checks tenta de novo uma vez e escala como `checks_unavailable`, sem gastar rodada nem encerrar o worker; `StopFailure` do Claude leva a `idle` com aviso. O lead move a base com `update_task_base`, só para commit alcançável fora da branch do worker. Worker ocioso com task aprovada fecha após `close_approved_after_minutes`, mantendo branch e worktree. | Rodadas e sessões perdidas por erro que o worker não causou; merge da base virava violação de escopo | Contar como check reprovado; recalcular a base sozinho a cada merge; apagar o worktree na aprovação |
| D46 | **Método de trabalho do lead (v0.1.7):** `/start` traz um roteiro por categoria de pedido e a tool `get_playbook` entrega o `octryx-playbook.md` do projeto com os perfis da run. O arquivo é congelado por run em `<data_dir>/runs/<run>/playbook.md` e só muda com `octryx policy apply`; link simbólico é recusado. Ao abrir, o lead espera o humano. | Cada sessão recomeçava sem saber como dividir, para quem mandar e quais checks usar | Skill só do Claude Code, que não serve aos outros harnesses; arquivo em `.octryx/`, que o git ignora; iniciar trabalho sozinho ao abrir |
| D47 | **Aprovação que não se perde (v0.1.7):** vencido o prazo, o hook nega e o pedido continua aberto. Aprovação tardia vira liberação de uso único por 30 min, presa à sessão, pasta e ação exata (comando ou entrada inteira da ferramenta). O relógio da task para por até 24 h; `deny` sempre vence; nada sobrevive ao reinício do daemon. | Pedidos expiravam sem o humano ver e a decisão tardia não chegava ao agente | Aumentar só o prazo do hook; liberar pelo caminho do arquivo; gravar liberações em disco |
| D48 | **Sandbox de SO do lead por padrão e recusa fechada no `auto` (v0.1.7):** `[policy] lead_sandbox` (padrão `os`; alternativa `none`) envolve o lead com Seatbelt/Landlock liberando o repositório/worktree, os diretórios Git (exceto `hooks/`), temporários, caches base e de build, estado do adapter e `lead_writable`/`sandbox_writable`, com leitura e rede abertas; workdir ou raiz Git em `HOME`, `/` ou ancestral é recusado. No Codex, `workspace-write`/`read-only` seguem no sandbox nativo (`harness`); `none` ou `danger-full-access` entram no sandbox do Octryx. `--no-sandbox` (antes ou depois do perfil, ou em `spawn --role lead`, nunca em worker nem após `--`) abre sem sandbox com aviso em stderr e não pode trocar em silêncio na retomada (`run.resume` recusa conflito). `worker_sandbox = "auto"` passa a recusar spawn quando o sandbox de SO está indisponível; só `"none"` roda sem sandbox. | Proteger o resto da máquina contra escrita acidental do lead sem bloquear build, Git ou rede, e impedir degradação silenciosa quando o sandbox do SO não existe | Deixar o lead sempre sem sandbox; continuar em `auto` sem proteção; aplicar deny-read no lead |
| D49 | **Análise estrutural de comandos destrutivos (v0.1.7):** com `[policy] destructive_guard` (ligado por padrão, congelado por run), o hook antes da ferramenta interpreta a estrutura do shell, resolve os alvos e nega, pede aprovação ou permite; vence a decisão mais restritiva entre ela e os padrões. É aviso antecipado: o limite real é o sandbox do SO, por isso o que não dá para analisar vira pedido de aprovação, exceto para worker com sandbox ativo. As consultas ao git têm prazo e, sem resposta, também viram pedido. Regra genérica de `rm -r` sai do `ask` padrão; o `deny` de `rm` fica. |
| D50 | **Ponto de retorno antes de comando que apaga (v0.1.7):** com `[policy] undo_checkpoints` (ligado por padrão, congelado por run, depende de `destructive_guard`), quando a análise marca que o comando apaga ou descarta algo no projeto e a decisão final é permitir (direta ou por aprovação), o daemon grava um snapshot do worktree em `refs/octryx/undo/<sessão>/<n>` antes de responder ao hook e publica `agents.<id>.undo_checkpoint`. Usa o mesmo código de snapshot dos checkpoints de pausa (índice temporário, sem tocar índice nem branch), pula árvore igual à do último ponto e guarda 20 por sessão. Prazo de 5 s que mata o git; falha só gera `warn!` e o comando segue. | Dá um caminho de volta para o que o guard permite e o sandbox não impede | Bloquear até o checkpoint terminar; stash |
| D51 | **Git do daemon não executa programa do repositório (v0.1.7):** snapshot e consulta de estado rodam num git dir temporário, sem a configuração do repositório; os demais comandos saem com hooks, fsmonitor e filtros anulados. Projeto com filtro (Git LFS) tem o checkout inicial feito dentro do sandbox do worker, com o ambiente dele. | A configuração do repositório é gravável pelos agentes e o daemon roda fora do sandbox | Confiar na configuração; anular só chaves conhecidas em todos os comandos |
| D52 | **Ação humana exige chamador fora de qualquer sandbox de agente (v0.1.7):** sem sessão resolvida pela árvore de processos, métodos `HumanAction` só passam se o peer existe e não está confinado pelo kernel. A marca é a do SO, herdada pelos filhos e que não se perde com `setsid` nem duplo fork: `sandbox_check(pid, NULL, 0)` da libSystem no macOS (diferente de 0 = confinado; pid morto também) e `NoNewPrivs` em `/proc/<pid>/status` no Linux (o lançador Landlock a liga; arquivo ilegível = confinado). Calculada ao aceitar a conexão; existência e marca são reavaliadas a cada chamada `HumanAction`, e peer morto é negado sempre (falha fechada), inclusive com daemon confinado. Se o próprio daemon está confinado (contêiner com no-new-privileges, daemon dentro de outro sandbox) a marca não distingue ninguém: vale só a árvore e o daemon registra um aviso na subida. Classes Agent, HumanRead e Public não mudam (hook, `octryx mcp` e `signal` rodam no sandbox). A sonda fica atrás do trait `ConfinementProbe`; só testes a injetam, sem variável de ambiente. A FFI fica isolada na crate `octryx-confinement`. | A árvore de processos é contornável por quem controla o processo; a marca do kernel não | Pedir token ou TTY ao humano; identificar pelo caminho do executável |
| D53 | **Proteção da configuração dos agentes e do Octryx no worktree (v0.1.8):** `PROTECTED_WORKTREE_PATHS` (`octryx.toml`, `octryx-playbook.md`, `.mcp.json`, `.claude/{settings.json,settings.local.json,hooks,agents,commands}`, `.codex`, `.kiro/{settings,hooks,agents}`, `.gemini/settings.json`, `.agents/hooks.json`) vale para Worker, Reviewer e Checks; o lead não muda. No Seatbelt a negação de escrita vem depois das liberações (inclusive a do worktree dentro do `data_dir` e a do `/private/tmp`), por caminho, então cobre arquivo ainda inexistente; `file-write-unlink` literal nos diretórios-pai (`.claude`, `.kiro`, `.gemini`, `.agents`), no worktree e nos ancestrais impede renomear ou remover o pai sem negar a criação de outros arquivos nele. Nenhum adapter grava nesses caminhos durante a sessão (o daemon materializa antes, fora do sandbox), então não há exceção por adapter. No Linux o Landlock não nega subpasta de raiz liberada sem impedir arquivo novo na raiz do worktree, então as regras não mudam. Nos dois sistemas, em `task.done` e antes dos checks, o daemon compara `base_commit..commit` (`git diff --name-only --no-renames`, pega apagado, renomeado e troca por link) e, se algum caminho protegido mudou (inclusive automação de CI, hooks e arquivos de build reconhecidos por `requires_delivery_approval`), abre um pedido `octryx:protected_paths` na fila de aprovações (até 10 arquivos, task e commit), sem recusar a entrega. A task fica `SUBMITTED` e o relógio dela para (`approval_wait`). Aprovar segue para os checks e vale só para aquele commit (nada é lembrado; outro commit pede de novo); negar aplica `SUBMITTED -> IN_PROGRESS` (`returned`, mesma rodada) com a nota do humano em `.octryx/feedback.md` e numa mensagem ao worker. `approval.decide` continua `HumanAction`: o lead não decide. Falha ao comparar com a base também abre o pedido. O hook nega `Write`/`Edit` do worker nesses caminhos com motivo claro, pelo fluxo normal de `deny`. | O worker grava no worktree inteiro e esses arquivos mudam o comportamento da próxima sessão do agente; no Linux só a checagem da entrega fecha isso | Landlock com os irmãos de cada pai (impede criar arquivo na raiz); recusar a entrega sem humano; escalar a task (não existe `SUBMITTED -> ESCALATED` e retomar zera a rodada) |

---

## 21. Questões em aberto

Resolvidas na Fase 0 (detalhes na [matriz](research/harness-capability-matrix.md#3-respostas-às-questões-em-aberto-architecturemd-21)):

- [x] Quanto cada harness expõe de estado? Claude Code e Codex expõem os três estados sem ler a tela (hooks e `OSC 7501`); o `agy` precisa da tela para `NeedsAttention`. → [§9](#adapters-por-harness-resultado-da-fase-0), D16
- [x] O ACP pode ser o protocolo comum? Não na v1: só o `agy` implementa ACP, e ele remove a TUI nativa. → D18
- [x] Timeout de tool MCP e impacto no `wait_for_events`: 60 s no Codex e no `agy`. → [§10](#tools-mcp-por-papel): 45 s por chamada, 300 s no servidor
- [x] Slash commands por sessão: por flag no Claude Code; por arquivos no worktree no Codex e no `agy`. → [§9](#adapters-por-harness-resultado-da-fase-0), D17
- [x] Id de sessão nativo: definido no spawn no Claude Code; via `notify`/`_meta` no Codex; via hooks/`_meta` no `agy`. → [§9](#adapters-por-harness-resultado-da-fase-0)
- [x] A tecla de prefixo conflita? `Ctrl-o` conflita nos três; o padrão passa a ser `Ctrl-]`. → D15

Em aberto:

- [ ] Quais terminais entram primeiro no modo de janela automática (Terminal.app, iTerm2, Ghostty, WezTerm, kitty)?
- [ ] O que fazer quando o lead pede `/pause` com um worker em `NeedsAttention` (diálogo de permissão aberto)?
- [ ] Política padrão de comunicação entre workers: livre via hub, ou só worker ↔ lead na v1?
- [ ] Sandbox: Docker, Podman ou o sandbox nativo de cada harness?
- [ ] Suporte a Windows (ConPTY) entra na v1?
- [ ] Grok e outros harnesses: quais entram na matriz de capacidades da Fase 0?

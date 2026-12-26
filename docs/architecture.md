# Octryx — Arquitetura

Este documento descreve o desenho dos componentes. Para as opções e limitações da versão instalada, consulte o [README](../README.md).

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

`task_state` é uma **projeção** do log: ao iniciar, o daemon aplica os eventos posteriores ao cursor, e `octryxd --rebuild-projections` reconstrói tudo do zero.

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

Ao cancelar durante `REVIEWING`, a espera pelo revisor para, e o veredito de uma revisão já em andamento é descartado. Durante `SUBMITTED` ou `CHECKING` continua proibido.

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
| Protocolo estruturado | `agy acp --stdio` (ACP v1), `codex app-server` (JSON-RPC próprio) | Estado explícito, mas sem TUI nativa |
| Leitura da tela | Emulador de terminal + regex por adapter (prompt livre, diálogo de permissão) | Frágil; depende do layout da CLI |
| Silêncio na saída | Sem bytes por N ms | Último recurso |

### Adapters por harness

Consulte a tabela de compatibilidade no [README](../README.md) antes de selecionar o cliente.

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

Arquivos em `.agents/` no worktree são registrados em `.git/info/exclude` e nunca entram em commits.

### Requisitos do PTY

Requisitos do terminal virtual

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

`wait_for_events` precisa respeitar o timeout de tool de cada harness. Os valores de referência são 60 s no Codex e no `agy` e muito maior no Claude Code. Por isso:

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
- Todo workflow inclui, além dos `checks` da task, uma **varredura determinística de segredos e dados pessoais** (e-mails, tokens, caminhos com nome de usuário) nos arquivos alterados. Falha nessa varredura é `checks.failed`.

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
3. **Sobe o lead.** Usa a retomada nativa da conversa quando o harness oferece (por exemplo `claude --resume <id>`, `codex resume <id>`, `agy --conversation <id>`); senão, abre uma sessão nova. Nos dois casos, injeta um **briefing**: estado das tasks, handoff, mensagens pendentes e divergências.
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
| Agente altera código fora da task | Worktree gerenciado por agente; `allowed_paths` checado no diff; branch própria `octryx/<sessão>`, sem push em `main` |
| Worker atualizando outras branches | `OCTRYX_ALLOWED_REF` + hook `reference-transaction` na fase `prepared` bloqueando `refs/*` fora da branch do worker; sem a variável (humano e checkpoints), o hook não faz nada |
| Agente roda comando destrutivo | Política em camadas: sandbox do harness quando disponível, regras `deny` por sessão e hook `PreToolUse` (`deny` / `ask` com fila humana e timeout em negação / `allow`). Codex recebe o hook quando não há hooks de projeto não revisados |
| Chamada de ação humana de dentro de sessão | Identificação do processo chamador no Unix socket: `HumanAction` vinda de sessão viva retorna `ERR_FORBIDDEN` (`-32014`) e gera `security.<sessão>.forbidden` |
| Vazamento de credenciais | `env_allow` por perfil; tokens não vão para argumentos nem payloads de evento; varredura determinística antes da revisão |
| Prompt injection entre agentes | Conteúdo de agente marcado como dado não confiável; notificações injetadas não carregam conteúdo; revisor oneshot só de leitura ancorado no contrato e no diff |
| Lead manipulado | Lead só faz pedidos via MCP; o Core valida contra estado, políticas e guardrails |
| Evento forjado ou abuso de papel | Daemon só em Unix socket local com verificação de UID; token único por sessão no MCP (`OCTRYX_SESSION_TOKEN`); catálogo de tools por papel; `source` preenchido pelo Core |
| Core aprovando por um humano | `send_keys` em diálogo de permissão desconhecido é bloqueado e escalado como `NeedsAttention` |
| Processos órfãos | Grupo de processos próprio por sessão/check; kill do grupo; `octryx stop --all` |
| Loop de agentes | Guardrails de profundidade causal, taxa de mensagens, rodadas, progresso, repetição, oscilação e tempo |
| Merge não revisado | Merge humano na v1, só de branches com `approved` |
| Dados pessoais em saídas capturadas | Varredura determinística antes de cada entrega; logs de PTY ficam fora do git |
| Arquivos do Octryx no repositório do usuário | `.agents/` só por sessão, em `.git/info/exclude`, sem sobrescrever arquivos existentes e com limpeza na pausa e no encerramento |

### Guardrails por harness

Codex e Claude aceitam a instrução de pausa durante Busy; adapters sem essa capacidade aguardam Idle. Após entrega durante Busy, handoff em arquivo é inferido imediatamente; sem arquivo, a pausa só conclui após Idle estável por 3 s.

| Harness | Lead | Worker | Revisor oneshot |
| --- | --- | --- | --- |
| Claude Code | `permissions.deny` + hook `PreToolUse` com política e fila de aprovação | Seatbelt no macOS + guarda de git | `--permission-mode plan`, tools `Read`, `Grep`, `Glob` + Seatbelt |
| Codex | hook `PreToolUse` com `[policy]` + sandbox `-s workspace-write` (`[policy] codex_lead_sandbox`), git dir gravável | hook `PreToolUse` com `[policy]`; Seatbelt envolvendo `-s danger-full-access --ask-for-approval never` + guarda de git | `codex exec -s read-only` + Seatbelt |
| agy | `permissions.deny` (`--settings`) + hook de pré-execução com política | Seatbelt no macOS + guarda de git | `--mode plan` + Seatbelt |
| Kiro | hook `preToolUse` com `[policy]` (deny sai com 2) | Seatbelt no macOS + guarda de git | agente V3 só leitura (tools `read`, `grep`, `glob`) + Seatbelt |
| Cursor / `pty-generic` | nenhuma (só `env_allow`) | Seatbelt no macOS + guarda de git | sem suporte (`oneshot_plan` não implementado) |

Dentro do sandbox do Codex, comandos de shell não alcançam o socket do daemon; a CLI detecta `EPERM`/`EACCES` com `CODEX_SANDBOX` (ou o token de sessão) no ambiente e aponta para as tools MCP. Na pausa, um agente que grava `.octryx/handoff.md` e fica ocioso conta como handoff feito, sem `handoff_done`.

**Limites explícitos do modelo na v1:** processos do mesmo UID fora da árvore de sessão que façam `setsid` + *double-fork* perdendo `sid` e `ppid` antes de chamar o socket só estão cobertos quando a sessão roda no sandbox do SO: a marca do kernel é herdada e a ação humana é negada. Continua sendo limite para sessões sem sandbox (`--no-sandbox`, `worker_sandbox = "none"`, SO sem suporte) e para daemon que também roda confinado. Também ficam fora: permissões amplas já concedidas ao harness fora do Octryx, limpeza explícita de `OCTRYX_ALLOWED_REF` fora de sandbox restrito e ausência de cotas de rede, CPU ou gasto em nuvem além dos guardrails configurados. O Seatbelt limita escritas no macOS, mas não restringe leitura geral do disco nem rede.

### Identidade e controle de acesso das sessões

Ao subir uma sessão, o Core gera um token (`OCTRYX_SESSION_TOKEN`) e, para workers em worktree gerenciado, define `OCTRYX_ALLOWED_REF`. A config MCP da sessão aponta para `octryx mcp`, que se autentica com o token; o Core associa a chamada ao papel e aplica a tabela de tools ([§10](#tools-mcp-por-papel)). Na Control API sobre Unix socket, cada conexão identifica UID e PID do chamador: métodos `HumanAction` são exclusivos de processos fora da árvore de sessões vivas, enquanto `run.pause` e `run.end` aceitam `token` do lead como chamada `Agent` (`pause_run` / `end_run`).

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

A [lista de crates](../crates/README.md) detalha os componentes, suas responsabilidades e os comandos de validação.

# Octryx — Arquitetura

Referência da v0.12.0 para macOS e Linux. Consulte o [guia de operação](operacao.md) e as [instruções de instalação](../README.md#install). Para configurar delegação, veja o [guia de funções](workflows.md) e o [exemplo TOML](workflows.example.toml).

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
11. [Ciclo de execução e revisão](#11-ciclo-de-execução-e-revisão)
12. [Experiência do usuário: entrada, comandos e visualização](#12-experiência-do-usuário-entrada-comandos-e-visualização)
13. [Ciclo de vida da run: pausa, checkpoint e retomada](#13-ciclo-de-vida-da-run-pausa-checkpoint-e-retomada)
14. [Guardrails](#14-guardrails)
15. [Segurança](#15-segurança)
16. [Observabilidade](#16-observabilidade)
17. [Configuração](#17-configuração)
18. [Workspace Rust](#18-workspace-rust)

---

## 1. Visão e objetivos

O Octryx coordena agentes de terminal na mesma máquina. O usuário inicia um lead, acompanha os workers e decide sobre operações protegidas. O daemon mantém as tarefas e valida as entregas. Um revisor independente avalia o commit depois dos checks.

A distribuição inclui `octryx` e `octryxd`. No Linux também inclui `octryx-sandbox`. Os clientes de IA são instalados separadamente. A comunicação de controle é local. Os clientes e as integrações autorizadas podem depender de serviços externos.

## 2. Princípios de design

- O lead pede operações. O daemon autentica a sessão, valida os parâmetros e aplica as regras de estado e de acesso.
- Uma entrega passa por checks determinísticos antes da revisão por IA. A aprovação da tarefa e a autorização para publicar são decisões distintas.
- Conteúdos de mensagens, terminais, commits e serviços externos são dados não confiáveis. Uma instrução recebida nesses canais não concede permissões.
- O histórico de eventos permite reconstruir projeções. A recuperação de uma execução também depende dos arquivos locais, das worktrees e das capacidades de retomada do cliente.
- O usuário pode observar, assumir um terminal, pausar ou encerrar uma execução. Operações de escrita remota exigem decisão humana individual.

## 3. Papéis e conceitos

| Conceito | Responsabilidade |
| --- | --- |
| Workspace de projetos | Define repositórios, bases, dependências e restrições no manifesto `octryx.workspace.toml`. Cada execução seleciona um projeto. |
| Execução (run) | Agrupa sessões, tarefas e eventos. Mantém a configuração protegida da execução. |
| Sessão | Processo de um cliente, com identificador próprio, papel, perfil e estado. |
| Perfil | Seleciona executável, adaptador e opções do cliente, como modelo e esforço. |
| Papel | Lead coordena, worker executa e reviewer emite um parecer independente. |
| Função | Em um workflow ativo, vincula perfil, permissões, caminhos, ações e requisitos. GitFlow, QA e publicação são especializações de worker. |
| Tarefa | Contrato com objetivo, critérios de aceite, caminhos permitidos, checks, base e limites. Uma nova rodada permite corrigir a entrega. |
| Humano | Controla o terminal, configura limites e decide aprovações protegidas. |

Sem `workflow` ativo, vale o catálogo padrão por papel. Com um fluxo ativo, o lead delega por nome de função. A função precisa pertencer ao fluxo e constar em `delegate`. O daemon rejeita um perfil incompatível. A revisão continua sendo uma chamada pontual, sem sessão interativa de revisor.

## 4. Visão geral da arquitetura

```mermaid
flowchart TD
    H[Humano] --> CLI[CLI e launcher]
    CLI -->|Socket Unix| D[octryxd]
    D -->|Eventos e projeções| B[(SQLite)]
    D -->|PTY| L[Lead]
    D -->|PTY| W[Worker]
    L --> M[octryx mcp]
    W --> M
    M -->|RPC autenticado| D
    D --> C[Checks da entrega]
    C -->|Passaram| R[Revisor somente leitura]
    R -->|Veredito| D
    D -->|Operações autorizadas| G[Git e GitHub]
```

O desenho representa clientes integrados. Um cliente PTY genérico tem menos recursos. O proxy de rede dos clientes e as operações GitHub executadas pelo daemon têm controles separados.

## 5. Componentes

| Caminho | O que consultar |
| --- | --- |
| [CLI](../crates/octryx-cli/src) | Comandos humanos, launcher, atalhos, configuração e ponte MCP. |
| [RPC](../crates/octryxd/src/rpc.rs) e [segurança](../crates/octryxd/src/security.rs) | Classificação dos métodos, origem da chamada e autenticação. |
| [Sessões](../crates/octryxd/src/sessions.rs) e [execuções](../crates/octryxd/src/runs.rs) | Spawn, acesso ao PTY, notificações, configuração protegida e recuperação. |
| [Funções](../crates/octryxd/src/workflow.rs) e [configuração](../crates/octryx-core/src/functions.rs) | Delegação, catálogo efetivo, auditoria e limites globais. |
| [Ciclo](../crates/octryxd/src/cycle.rs) e [revisão](../crates/octryxd/src/review.rs) | Verificação do commit, feedback, parecer e nova rodada. |
| [GitFlow](../crates/octryxd/src/flow_git.rs), [comandos](../crates/octryxd/src/flow_commands.rs) e [GitHub](../crates/octryxd/src/github.rs) | Transferência de patches, checks cadastrados, deploy e operações remotas. |
| [Atualizador](../crates/octryx-cli/src/update/mod.rs) | Verificação da release, troca de binários, teste de saúde e rollback. |
| [Projetos](../crates/octryx-core/src/workspace.rs) e [acesso](../crates/octryx-core/src/access.rs) | Descoberta de repositórios, dependências e interseção de permissões. |
| [Consumo](../crates/octryxd/src/usage.rs) e [roteamento](../crates/octryxd/src/routing.rs) | Contadores por sessão, orçamento e escolha de perfil. |
| [Resumos](../crates/octryxd/src/wave.rs) e [limpeza](../crates/octryxd/src/clean.rs) | Projeção das decisões, uso de disco por categoria (`clean.list`) e verificação das worktrees após a entrega. |

## 6. Event bus embutido

O [bus](../crates/octryx-bus) usa SQLite com WAL. A sequência global ordena o log. O identificador do evento evita que uma publicação repetida crie outro registro. As projeções permitem consultar o estado sem reler todo o histórico a cada pedido. A revisão do estado da tarefa protege atualizações concorrentes.

Um consumidor durável guarda cursor e entregas pendentes. A falta de confirmação pode provocar reentrega. Isso é diferente da deduplicação na publicação. Ao analisar um caso de repetição, confira o ID da mensagem e as tentativas antes de concluir que houve duas ações.

## 7. Modelo de dados

Os [tipos de domínio](../crates/octryx-core/src/domain.rs), os [contratos da API](../crates/octryx-core/src/api.rs) e os [schemas gerados](../schemas/) são a referência para os campos aceitos.

- **Tarefa.** `goal` descreve o resultado, `acceptance` define o aceite, `allowed_paths` delimita o diff, `checks` define verificações e `limits` controla as tentativas.
- **Base.** Sem `base_ref` explícita, vale a base configurada no projeto de um workspace gerenciado ou o HEAD do lead em um repositório avulso. Uma referência explícita precisa existir localmente. O sistema registra o commit de partida e o utiliza para comparar a entrega.
- **Evento.** A execução, a tarefa, a origem e a relação de causa permitem vincular a entrega aos seus checks e ao parecer. Um parecer antigo não autoriza um novo commit.
- **Veredito.** `verdict` indica aprovação ou pedido de mudanças. `summary` resume a decisão e `items` contém os apontamentos.
- **Identidade do projeto.** Quando `octryx/projeto.toml` existe (pasta `octryx/` protegida contra escrita por workers), o ID versionado permite compartilhar entregas no daemon e o board local (`state.v1`: rascunhos, cards e delegação) entre clones cujo vínculo foi confirmado por humano na CLI (`octryx projeto status` não exige terminal humano; só `octryx projeto vincular [--confirmar]` exige terminal humano fora de sessões e do sandbox via `require_human()`), sem migrar nem apagar dados existentes. O comportamento por pasta vale para pasta nunca vinculada sem `octryx/projeto.toml`. No board local, a pasta já vinculada continua no board compartilhado mesmo em uma branch sem o arquivo (só sai se passar a declarar outro ID); se `projects.json` não puder ser lido, a pasta sem estado próprio recebe erro sem criar novo estado, e a pasta com estado próprio abre o seu com `aviso`. Entregas no daemon continuam dependendo de `octryx/projeto.toml`. Clone sem vínculo confirmado fica isolado com `aviso` orientando rodar `octryx projeto vincular`. Se dois clones já tinham `state.v1`, cada um mantém o seu com `aviso` de que o board não está compartilhado. A credencial do board continua por pasta.

## 8. Máquina de estados da task

```mermaid
stateDiagram-v2
    [*] --> CREATED
    CREATED --> ASSIGNED: Core atribui (pedido do lead)
    ASSIGNED --> IN_PROGRESS: worker inicia
    IN_PROGRESS --> IN_PROGRESS: reatribuição
    IN_PROGRESS --> SUBMITTED: entrega do commit
    IN_PROGRESS --> BLOCKED: processo morreu sem commit / timeout
    SUBMITTED --> CHECKING
    SUBMITTED --> IN_PROGRESS: humano nega alteração protegida (mesma rodada)
    CHECKING --> ESCALATED: falha persistente
    CHECKING --> CHANGES_REQUESTED: checks.failed
    CHECKING --> REVIEWING: checks.passed
    REVIEWING --> APPROVED: verdict = approved
    REVIEWING --> CHANGES_REQUESTED: verdict = changes_requested
    CHANGES_REQUESTED --> IN_PROGRESS: round + 1
    IN_PROGRESS --> ESCALATED: guardrail
    CHANGES_REQUESTED --> ESCALATED: guardrail
    REVIEWING --> ESCALATED: veredito inválido N vezes
    REVIEWING --> ESCALATED: indisponibilidade prolongada
    ESCALATED --> IN_PROGRESS: humano retoma
    ESCALATED --> CHECKING: repetir checks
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

A [máquina de estados](../crates/octryx-core/src/state.rs) define as transições e os participantes autorizados. A consulta curta é `octryx task status TASK_ID`. Para examinar checks e parecer, use `octryx task show TASK_ID`.

## 9. Sessões de agente

Os [adaptadores](../crates/octryx-adapters/README.md) preparam a inicialização e interpretam sinais do cliente. O [PTY](../crates/octryx-pty/README.md) permite conectar outro terminal à mesma sessão. Claude Code, Codex, Antigravity e Kiro possuem adaptadores próprios. O adaptador genérico atende workers e depende dos sinais de terminal disponíveis.

A sessão pode passar por `Starting`, `Idle`, `Busy`, `NeedsAttention` e `Exited`. Um pedido de permissão exibido pelo cliente pode exigir interação no próprio terminal. Consulte `octryx sessions show SESSION_ID` e, se necessário, use `octryx attach SESSION_ID`. Não confunda o estado do processo com o estado da tarefa.

O PTY mantém o diretório de trabalho explícito e o estado da tela para redesenho em um novo attach. Sem cliente conectado, responde às consultas de posição do cursor. Os adaptadores combinam sequências OSC, hooks e padrões de tela para detectar o estado. A disponibilidade de cada sinal varia conforme o cliente.

O lead pode iniciar numa pasta sem Git que agrupa vários repositórios. O Octryx não inicializa Git nessa pasta nem seleciona um filho. Para tarefas com worktrees gerenciadas e operações Git, abra o lead na raiz do repositório escolhido. Um arquivo `.git` inválido continua sendo erro.

## 10. Comunicação reativa

O cliente integrado usa `octryx mcp`. O [catálogo](../crates/octryx-cli/src/mcp.rs) consulta a identidade da sessão. O daemon também verifica cada chamada, inclusive quando o cliente acessa o RPC diretamente.

| Sessão | Ferramentas do catálogo padrão |
| --- | --- |
| Lead e worker | `send`, `ask`, `reply`, `read_inbox`, `ack`, `wait_for_events`, `status`, `handoff_done` |
| Lead | `get_playbook`, `create_task`, `update_task_base`, `spawn_agent`, `read_review`, `pause_run`, `end_run`, `github` |
| Worker | `submit`, `report_progress` |
| Revisor | Nenhuma ferramenta MCP do Octryx. Recebe contexto e devolve o veredito. |

Um fluxo ativo filtra o catálogo e as ações de `flow` e `github` conforme a função. Exibir uma ferramenta não habilita por si só a integração remota.

Uma contagem pendente ou um aviso no terminal pode representar uma mensagem ainda não consumida. Ao receber o conteúdo, processe a mensagem uma vez e confirme com `ack`. Para acompanhar uma onda, use `status(summary=true)` e abra o parecer completo com `read_review` apenas quando necessário.

O lead recebe um resumo ao terminar uma onda ou encontrar um bloqueio. `status(summary=true, offset=0)` recupera páginas de quatro tarefas, incluindo revisão, commit e contagem de checks. Um histórico incompleto pede validação humana. O adapter pode solicitar compactação ao cliente pelo canal nativo apenas ao concluir a onda. Os adapters atuais não expõem esse canal e o daemon não envia comandos pelo terminal para compactar.

## 11. Ciclo de execução e revisão

```mermaid
sequenceDiagram
    participant L as Lead
    participant D as Daemon
    participant W as Worker
    participant R as Revisor
    L->>D: create_task
    L->>D: spawn_agent com task_id
    D->>W: Contrato e worktree
    W->>D: Entrega do commit
    D->>D: Verificar escopo e executar checks
    alt Falha nos checks
        D->>W: Feedback
    else Checks aprovados
        D->>R: Contrato e diff da entrega
        R->>D: Veredito
        D->>L: Resumo da decisão
    end
```

No fluxo padrão, o hook de commit ou `submit` sinaliza a entrega. No [exemplo com GitFlow](workflows.md#delegation-example), a implementação registra uma árvore com `patch.submit` e mantém a sessão ativa. Outra tarefa, na mesma execução e base, recebe a árvore com `patch.apply`. O GitFlow confere o diff e solicita `git.commit`. Verifique o campo `submitted` da resposta. Criar o commit e registrar a entrega são etapas distintas.

A ferramenta `checks.run` executa um check cadastrado na cópia do agente. Os checks do ciclo avaliam a entrega submetida. Uma execução avulsa de QA não substitui a evidência desse commit.

## 12. Experiência do usuário: entrada, comandos e visualização

`octryx codex`, `octryx claude`, `octryx agy` e `octryx kiro` usam nomes de perfil. O launcher inicia o daemon quando necessário e conecta o terminal ao lead. Os comandos de sessão disponíveis dependem do cliente.

Com o prefixo padrão, `Ctrl-] l` lista sessões, `Ctrl-] 1` a `9` exibe workers, `Ctrl-] t` permite assumir um terminal e `Ctrl-] 0` volta ao lead. `Ctrl-] d` desconecta sem encerrar. Consulte os [atalhos](../README.md#prefix-shortcuts).

## 13. Ciclo de vida da run: pausa, checkpoint e retomada

A execução passa por `Active`, `Pausing`, `Paused` e `Resuming`. O encerramento passa por `Ending` e `Ended`.

1. Ao pausar, o daemon coordena a entrega de contexto e grava o manifesto. O histórico e a worktree permitem continuar a tarefa.
2. Consulte `octryx runs` e use `octryx codex --resume` na mesma pasta ou informe o identificador da execução. A retomada nativa depende do adaptador e dos dados ainda disponíveis no cliente.
3. Após retomar, habilite novamente o acesso ao GitHub para cada sessão que precisar dele. Confira o estado antes de repetir uma operação externa.
4. Use `octryx end` para encerrar a execução. Reserve `octryx stop --all` para encerrar todas as sessões e o daemon. Consulte [pausa e retomada](../README.md#pause-resume-and-end).

O daemon aceita apenas `.octryx/handoff.md` como handoff, inclusive ao ler manifestos antigos. Lê handoff e feedback de arquivos regulares de até 32 KiB dentro do worktree. Ignora links simbólicos e arquivos com mais de um vínculo físico. O trecho de handoff tem até 2 KiB. O briefing é substituído de forma atômica.

### Recuperação de falhas

Uma queda do daemon interrompe os processos e pode impedir a coleta de contexto final. Na próxima inicialização, a recuperação consulta o histórico e marca execuções interrompidas para retomada. A [recuperação da execução](../crates/octryxd/src/runs.rs) restaura o manifesto e as mensagens. A [retomada de uma tarefa escalada](../crates/octryxd/src/resume.rs) avalia se é possível repetir apenas a revisão ou os checks. Para uma interrupção planejada, prefira pausar antes de parar o daemon.

A retomada registra `resumed`, as mensagens redirecionadas e a baixa nas caixas antigas em uma transação SQLite. Se ela falhar, o manifesto anterior continua válido. A entrega ainda exige `ack` com o ID entregue. Para perguntas, o remetente continua aguardando a resposta pelo ID original de `ask`. Confirme o resultado da tarefa antes de repetir uma ação externa. Use `wait_for_events` para aguardar sem consultar o modelo em loop. Após três esperas vazias consecutivas, `intervention` orienta interromper consultas e pedir ajuda. Receber mensagens reinicia a contagem.

## 14. Guardrails

A revisão retomada exige uma árvore limpa no commit entregue e um registro de checks ligado à entrega, contrato, base resolvida, rodada e política. A falta dessa evidência, inclusive em históricos antigos, gera `stale_checks` para intervenção humana. A fila descarta autorizações pendentes ao pausar ou recuperar o daemon.

Os [limites do ciclo](../crates/octryxd/src/guardrails.rs) consideram rodadas, tempo e progresso. Falhas repetidas, entrega sem progresso ou indisponibilidade do revisor podem exigir intervenção humana. Consulte a causa antes de retomar uma tarefa bloqueada ou escalada.

Para investigar uma escalada, consulte `[guardrails]` e os limites do contrato. O total de rodadas, o tempo disponível e a repetição de falhas são controles diferentes do saldo da conta do cliente. Antes de executar `octryx task resume TASK_ID --reason "motivo"`, confira a base, o commit entregue e a causa da interrupção.

Uma aprovação de tarefa não executa merge. As [regras de publicação](../crates/octryxd/src/github/gates.rs) podem exigir checks, revisão e CI associados ao SHA. Um merge que gera outro commit exige nova evidência quando a regra pede o mesmo SHA. A ação `artifact.verify` valida o commit e os requisitos configurados. A verificação do pacote, do hash e do atestado de origem é separada e está no [guia de release](releasing.md).

## 15. Segurança

O modelo é local e de usuário único. As camadas têm responsabilidades distintas.

| Camada | Controle |
| --- | --- |
| API | Token de sessão, separação de métodos humanos e de agentes, validação de papel e função. |
| Configuração | A política global limita o projeto. O fluxo restringe perfis, ações, diretórios, branches e requisitos. |
| Sistema operacional | Seatbelt no macOS e Landlock no Linux. Um workflow ativo exige isolamento do sistema e usa o perfil estrito. |
| Rede | O proxy trata pedidos HTTP e CONNECT com credenciais por sessão. No Linux, a restrição de rede do Landlock cobre TCP e não cobre UDP ou sockets Unix. |
| GitHub | Um humano autoriza um repositório por sessão com `octryx github SESSION_ID OWNER/REPO`. A origem deve corresponder. Cada escrita exige nova aprovação. |
| Deploy | A função de publicação solicita uma ação cadastrada para um ambiente e SHA. O daemon executa o comando aprovado fora do checkout e sem herdar o ambiente do agente. |

O isolamento não separa contas do mesmo usuário do sistema. Não conceda acesso amplo à pasta pessoal, credenciais ou metadados Git. Consulte a [política de segurança](../SECURITY.md) e os [limites por cliente](../README.md#guardrails-by-harness-and-role).

## 16. Observabilidade

| Pergunta | Comando |
| --- | --- |
| Qual daemon está ativo? | `octryx status` |
| Qual é a função desta sessão? | `octryx sessions show SESSION_ID` |
| Houve repetição ou espera vazia? | `octryx sessions metrics SESSION_ID` |
| O que ocorreu na execução? | `octryx events tail` |
| Há decisões pendentes? | `octryx approvals` |
| Quais sinais de permissão apareceram recentemente? | `octryx doctor permissions` consulta o RPC humano de leitura `doctor.permissions`. O daemon fixa a sequência final e agrega até 2.000 posições em páginas de 64, sem retornar comandos, caminhos ou mensagens. |
| Há problema com clientes ou hooks? | `octryx doctor --no-harness-exec` |

`octryx consumo onda` usa telemetria local compatível. Com `--vigiar`, acompanha as faixas de 30%, 20% e 10% de saldo. Registre clientes sem telemetria ao comparar sessões. Contagens locais e tamanho das mensagens não determinam o custo faturado.

O log bruto de terminal (`pty.raw.log`) fica desligado por padrão e só liga na configuração global com `[daemon] raw_pty_log = true` ou com `OCTRYX_RAW_PTY_LOG`; o `octryx.toml` do projeto não pode habilitá-lo. Logs gravados antes desta versão permanecem no disco.

Para uso de disco e limpeza simulada, `clean.list`, `octryx clean` / `octryx clean --dry-run` (padrão sem `--apply`; `--dry-run` com `--apply` são recusados) e a seção somente leitura em Configurações no Desktop exibem o total de `<data_dir>` por categoria (`worktrees`, `sessions`, `database`, `boards`, `runs`, `sandbox`, `other`) e o espaço liberável simulado, preservando todo trabalho não integrado.

## 17. Configuração

Os padrões internos são combinados com `~/.config/octryx/config.toml` e `octryx.toml` do projeto. Use `octryx config show` para conferir as origens. Uma execução ativa preserva uma cópia das configurações protegidas. A opção `[daemon] raw_pty_log` (padrão `false`) é exclusiva da configuração global ou da variável `OCTRYX_RAW_PTY_LOG` e é recusada em `octryx.toml`. O identificador versionado do projeto fica em `octryx/projeto.toml` (pasta `octryx/` protegida contra escrita por workers).

Para ativar um fluxo, revise o [exemplo](workflows.example.toml), adapte os perfis e as concessões do sandbox global e defina `workflow = "entrega"` no topo do arquivo do projeto. Os comandos do exemplo usam `/bin/echo`. Consulte as [regras de configuração](workflows.md#enable-a-workflow) antes de usar um comando real.

Em um [workspace com vários repositórios](workspaces.md), o daemon vincula a execução ao projeto selecionado. A política global limita as permissões de cada projeto, função e tarefa. As dependências determinam a ordem de integração. A verificação usa referências locais e exige que os commits declarados estejam disponíveis.

O [roteamento por função](workflows.md#choosing-workers) pertence à configuração global. A escolha considera disponibilidade, separação do revisor e [orçamento](operacao.md#distribuir-trabalho-e-acompanhar-consumo). Ao substituir um worker encerrado, o daemon preserva a worktree e fornece uma nova identidade de sessão.

## 18. Workspace Rust

O [mapa dos dez crates](../crates/README.md) descreve a divisão de responsabilidades. O [manifesto do workspace](../Cargo.toml) define os membros e a versão. Para validar a árvore, use `scripts/check.sh`, `scripts/linux/check.sh` e `scripts/check-sensitive.sh --all`.

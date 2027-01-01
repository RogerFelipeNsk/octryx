# Octryx como esteira de entrega de software

> **Rascunho histórico.** O [plano consolidado](esteira/README.md) registra as decisões atuais sobre Desktop, monday.com e ordem das entregas.

**Rascunho para refinamento · 30 de dezembro de 2026**

A proposta é que o desenvolvedor possa apontar o Octryx para um repositório, preparar o projeto e a equipe, escolher um card do board e acompanhar a entrega até o resultado combinado. A qualquer momento, a central deve responder a quatro perguntas.

- O que estamos entregando e por quê?
- Quem está trabalhando em quê, com qual modelo e em qual ambiente?
- O que já foi comprovado e o que impede o próximo passo?
- Qual decisão depende de mim?

Este documento distingue as capacidades atuais das ideias para o produto. Os comandos `octryx onboard` e `octryx deliver`, as novas pastas, as telas e os números dos exemplos são propostas para discussão. A tarefa **NF-342 · Cancelamento de nota fiscal** é fictícia. As ondas ainda não têm versão ou prazo definidos.

## 1. A experiência de ponta a ponta

Imagine abrir um repositório legado e pedir ao Octryx que conduza uma entrega. Na primeira visita, ele identifica o que já está documentado e o que precisa de esclarecimento. Nas próximas, mostra apenas mudanças relevantes ou lacunas relacionadas à tarefa escolhida.

```text
Preparar projeto → Conferir equipe → Importar card → Refinar → Planejar
                                                                ↓
                                                 Preparar worktrees
                                                                ↓
                                        Implementar → Testar → Revisar
                                             ↑                    │
                                             └── corrigir ────────┤
                                                                  ↓
                               Aprender ← Comprovar entrega ← PR e CI
```

Cada projeto define o que significa entregar. Para uma biblioteca pode ser publicar uma versão. Para uma aplicação pode ser validar a mudança em homologação. Para uma equipe que centraliza a integração, o compromisso pode terminar no PR revisado.

| Etapa | Quem conduz | O que permite avançar |
| --- | --- | --- |
| Preparação | Octryx e responsável pelo projeto | Contexto mínimo e forma de validar o trabalho identificados |
| Equipe | Operador e Octryx | Perfis disponíveis, permissões e limites conferidos |
| Entrada | Integração com o board | Card identificado, origem e revisão registradas |
| Refinamento | Lead e responsável pelo produto | Objetivo, escopo e critérios de aceite verificáveis |
| Planejamento | Lead e Octryx | Subtarefas, dependências, responsáveis e riscos definidos |
| Isolamento | Octryx | Base, branch, worktree e permissões confirmadas |
| Implementação | Agentes responsáveis | Alterações submetidas com identificação da revisão |
| Validação | Checks, QA e revisão independente | Evidências suficientes para a revisão em análise |
| Entrega | Responsável pela integração ou release | Marco acordado atingido e comprovado |
| Fechamento | Lead, Octryx e operador | Resultado registrado, board reconciliado e aprendizados propostos |

Uma etapa pode aguardar uma pessoa, voltar para correção ou ficar bloqueada. A central deve mostrar o motivo, quem pode resolver e qual será a próxima ação.

## 2. Quando um repositório está pronto?

**Primeira decisão de produto:** quais informações são indispensáveis para iniciar uma entrega, quais dependem do tipo de tarefa e quais podem ser aprendidas ao longo do trabalho?

### Onboarding inteligente

Comando proposto para a primeira visita ao projeto.

```sh
octryx onboard
```

1. Localizar a raiz Git, os componentes, os manifestos, os testes e as configurações de CI. Identificar monorepos e projetos que dependem de outros repositórios.
2. Ler as fontes de conhecimento existentes, incluindo README, AGENTS.md, documentação, decisões de arquitetura e playbook. Respeitar os limites de leitura e excluir segredos.
3. Apresentar cada conclusão com sua origem. Distinguir o que foi encontrado em arquivo, o que foi inferido, o que foi executado com sucesso e o que uma pessoa confirmou.
4. Apontar contradições e perguntar apenas o que ainda afeta a entrega. Se o README e a CI usam comandos diferentes, mostrar os dois e perguntar qual é a referência.
5. Propor um plano de preparação, com mudanças revisáveis. Executar verificações permitidas e registrar o resultado.
6. Reavaliar as informações quando as fontes mudarem. Permitir que o desenvolvedor corrija a interpretação sem repetir todo o processo.

### Roteiro de descoberta

| Área | Perguntas para o projeto | Fontes iniciais |
| --- | --- | --- |
| Produto | Qual problema resolve? Quem utiliza? Como perceber uma regressão? | README, documentação de produto, exemplos |
| Negócio | Quais regras são invariantes? Quem esclarece exceções? | Domínio, testes, glossário, responsável pelo produto |
| Arquitetura | Onde ficam as responsabilidades? Quais dependências são proibidas? | Diagramas, decisões, módulos e interfaces |
| Tecnologias | Quais linguagens, versões, ferramentas e serviços são necessários? | Manifestos, arquivos de versão e dependências fixadas |
| Desenvolvimento | Como instalar, compilar, executar e reproduzir um problema? | Scripts, ambiente local, CI |
| Dados | Como aplicar e reverter migrations? Há dados de teste seguros? | Migrations, fixtures, documentação do banco |
| Testes | Como provar cada tipo de alteração? O que exige ambiente externo? | Suítes, CI, cenários de aceite |
| Qualidade | Quais padrões, verificações e limites são obrigatórios? | Linters, formatadores, guias de contribuição |
| Segurança | Quais áreas são sensíveis? Quais acessos exigem autorização? | Política global, regras do projeto, SECURITY.md |
| Git | Qual base usar? Como nomear branches, commits e PRs? | Histórico, guias, proteções da branch |
| Gestão | Em qual board estão as tarefas? Como mapear estados e prioridades? | Configuração do conector, fluxo da equipe |
| Entrega | Onde termina a responsabilidade da equipe? Como verificar e reverter? | Pipelines, runbooks, regras de release |
| Documentação | O que deve mudar junto com o código? | Guias, contratos de API, changelog |
| Aprovações | Quem decide sobre escopo, risco, integração e publicação? | Responsáveis por área, políticas e permissões |

### Exemplo de diagnóstico

```text
OCTRYX  /  projeto piloto                              Preparação

✓ Stack identificada              Rust · Cargo.toml
✓ Estrutura do repositório        Workspace
✓ Compilação executada            cargo build
✓ Testes identificados            cargo test · execução pendente
✓ Regras de contribuição          AGENTS.md
✓ Pipeline de CI                  GitHub Actions

! Regras de negócio               Falta confirmar comportamento de expiração
! Critérios de entrega            Quem aprova uma mudança de API?
○ Integração com board            Escolher origem das tarefas
○ Estratégia de publicação        Necessária antes de publicar

[ Completar configuração ]       [ Revisar fontes ]
```

**Hipótese para o mínimo necessário.** Para uma mudança de código, exigir objetivo, limites de alteração, base conhecida, forma de verificar o resultado e responsável por decisões pendentes. Uma investigação pode começar sem configuração de deploy. Uma alteração fiscal pode exigir regras de negócio confirmadas antes de iniciar a implementação.

Quando os testes já falham na base, registrar essa condição. O operador deve conseguir distinguir a falha preexistente de uma regressão introduzida pela entrega.

## 3. Conhecimento versionado do projeto

O conhecimento reutilizável deve acompanhar o repositório. Se uma explicação já existe, referenciá-la. Criar conteúdo novo apenas para lacunas relevantes.

Estrutura candidata, com nomes e localização ainda em discussão.

```text
meu-projeto/
├── AGENTS.md
├── octryx.toml
├── octryx-playbook.md
└── .octryx/
    ├── knowledge/
    │   ├── product.md
    │   ├── architecture.md
    │   ├── business-rules.md
    │   ├── development.md
    │   └── testing.md
    ├── workflows/
    │   ├── feature.toml
    │   ├── bugfix.toml
    │   ├── refactor.toml
    │   └── release.toml
    ├── skills/
    │   ├── refinement/
    │   ├── implementation/
    │   └── review/
    └── templates/
        ├── task.md
        ├── pull-request.md
        └── delivery.md
```

O runtime já usa arquivos em `.octryx/`, como `task.json` e `feedback.md`. Antes de adotar a estrutura, decidir como separar material versionado de arquivos gerados, inclusive nas regras de limpeza de worktrees.

Cada informação relevante deve indicar fonte, revisão ou data da última verificação, status de confirmação e responsável quando conhecido. Uma entrega em andamento precisa conservar a referência ao contexto usado no início. Mudanças no playbook, nas regras ou nos critérios do card devem ficar visíveis para revisão.

## 4. Quem controla o processo e onde ficam as skills?

Recomendação inicial: o Octryx mantém o estado da entrega e oferece um catálogo de skills portável entre clientes. O lead interpreta o problema e propõe decisões técnicas. O motor do Octryx verifica se cada ação está autorizada e se as evidências permitem avançar.

| Camada | Responsabilidade | Exemplo |
| --- | --- | --- |
| Núcleo do Octryx | Estado, dependências, permissões, limites, evidências e recuperação | Impedir integração sem revisão exigida |
| Skills de engenharia | Orientar atividades repetíveis em diferentes projetos | Refinamento, planejamento, TDD, revisão e validação |
| Skills do projeto | Explicar domínio, convenções e procedimentos específicos | Cancelamento fiscal, validação de tributos, migrations |
| Skills do harness | Aproveitar capacidades próprias do cliente de IA | Recursos nativos do Claude, Codex ou Kiro |
| Conectores | Executar operações externas autorizadas e retornar resultados verificáveis | Ler card, comentar, consultar CI, abrir PR |

### Exemplo de catálogo

```text
Engenharia     task-refinement · technical-planning · test-driven-development
               code-review · security-review · delivery-validation
Integrações    clickup · jira · github · linear
Projeto        emitir-nota-fiscal · validar-tributacao · criar-migration
```

Uma skill de board pode explicar como a equipe interpreta colunas, escreve critérios e registra o progresso. A autenticação e as operações de leitura e escrita ficam sob controle do conector. O conteúdo do card é dado de trabalho e não pode ampliar permissões.

Uma skill de testes orienta a escolha dos cenários. A aprovação da etapa depende do resultado obtido pelo Octryx na revisão correta. Trocar o lead de Claude para Codex deve preservar o plano, as regras e a trilha da entrega.

**A definir:** como identificar e versionar skills, resolver nomes repetidos, verificar compatibilidade com cada harness e apresentar limitações antes de iniciar. Carregar somente o conteúdo necessário para a etapa e registrar quais versões orientaram a execução.

## 5. Configuração global, projeto e equipe

Hoje, `octryx setup` configura o ambiente global em `~/.config/octryx/config.toml`. O comando `octryx setup --project` atende ao repositório. A configuração efetiva pode ser revisada com `octryx config show`.

| Nível | O que deve decidir |
| --- | --- |
| Instalação global | Clientes disponíveis, permissões máximas, comandos autorizados, limites e integrações de confiança |
| Repositório | Workflow escolhido, regras locais, documentação, checks aplicáveis e preferências de equipe |
| Entrega | Card, objetivo, critérios, escopo, base e escolhas permitidas para aquela execução |
| Sessão | Perfil efetivo, modelo, função, permissões e opções usadas no lançamento |

Preservar a precedência atual e as proteções globais. O projeto pode restringir acessos. Configurações privilegiadas, como delegação e comandos registrados, permanecem sob controle global conforme as [regras de workflow](workflows.md).

### Exemplo de montagem da equipe

```text
OCTRYX  /  Configuração da equipe

FUNÇÃO            CLIENTE       MODELO          ORIGEM
Orquestração      Claude        Opus            Global
Planejamento      Codex         GPT             Projeto
Implementação     Kiro          Auto            Global
Revisão           Claude        Sonnet          Projeto
Segurança         Codex         GPT             Global
QA                Kiro          Auto            Global

Agentes simultâneos  4     Rodadas de correção  3     Limite  60 min

[ Editar equipe ]    [ Testar configuração ]    [ Salvar ]
```

Os nomes de modelos são ilustrativos. Diferenciar modelo configurado, modelo solicitado ao iniciar e modelo confirmado pelo cliente. Se o cliente não informa o modelo efetivo, exibir **não informado**. Aplicar o mesmo princípio à janela de contexto, ao consumo e ao custo.

Uma função é uma responsabilidade. O plano pode prever seis funções e ter apenas três sessões ativas. Uma correção pequena pode precisar de implementação e revisão. Uma mudança em pagamentos pode exigir segurança, QA e aprovação de negócio. A central deve explicar quais funções foram escolhidas e por quê.

## 6. Do board ao contrato de entrega

Comando proposto para selecionar uma tarefa.

```sh
octryx deliver NF-342
```

1. Resolver o board e o projeto configurados. Se houver ambiguidade, mostrar as opções.
2. Ler o card, seus critérios, dependências, anexos relevantes e comentários autorizados.
3. Registrar a origem, o identificador externo e a versão consultada. Procurar entregas existentes para o mesmo card antes de criar outra.
4. Cruzar o pedido com o conhecimento do projeto. Apresentar objetivo, escopo, riscos, dúvidas e proposta de conclusão.
5. Criar o contrato de entrega. Vincular cada subtarefa ao card original e aos critérios que ela atende.
6. Atualizar o board apenas nos marcos configurados e autorizados. Se uma escrita falhar, mostrar a pendência e evitar duplicar comentários ou movimentações.

### Definition of Ready · quando começar a implementar

```text
NF-342   Implementar cancelamento de nota fiscal

✓ Objetivo e contexto identificados
✓ Critérios já descritos no card importados
✓ Dependências e áreas afetadas mapeadas
! Qual deve ser o comportamento após timeout do provedor?
! Qual prazo de cancelamento se aplica a este cenário?

[ Responder ]    [ Ver fontes ]    [ Abrir card original ]
```

O lead investiga primeiro o código, testes e documentação. O operador recebe as dúvidas que ainda exigem decisão, com impacto e opções quando disponíveis. Registrar a resposta e refletir a decisão nos critérios de aceite.

Se o card mudar durante a execução, comparar as versões, indicar quais subtarefas ou evidências são afetadas e solicitar replanejamento quando necessário.

### Exemplo de mapeamento do board

| Evento no Octryx | Estado sugerido no board |
| --- | --- |
| Card escolhido e pronto | A fazer |
| Implementação iniciada | Fazendo |
| Dependência externa impede avanço | Impedimento |
| Evidências disponíveis para aceite | Aprovação |
| Marco de entrega confirmado | Feito |

O mapeamento pertence à equipe. Uma pausa deliberada e um bloqueio externo podem ter estados diferentes. Se a entrega foi realizada e a sincronização falhou, mostrar os dois fatos separadamente.

## 7. Planejamento, dependências e worktrees

A unidade que o usuário acompanha é a **entrega**. Um card pode exigir várias tarefas, sessões e rodadas. A identidade da entrega precisa sobreviver a pausas, reinícios e substituições de agentes.

O lead propõe o plano. Cada subtarefa recebe um objetivo, critérios de aceite, caminhos permitidos, dependências, função responsável, base e verificações. O Octryx valida o plano antes de distribuir o trabalho.

| ID | Subtarefa da NF-342 | Depende de | Evidência esperada |
| --- | --- | --- | --- |
| T01 | Investigar as regras fiscais | — | Regras e exceções confirmadas |
| T02 | Modelar o domínio de cancelamento | T01 | Contrato e testes de domínio |
| T03 | Integrar o provedor | T02 | Testes do contrato e de falha |
| T04 | Criar o endpoint da API | T03 | Testes de integração da API |
| T05 | Implementar a interface | T02 | Fluxos visuais validados com contrato acordado |
| T06 | Verificar o fluxo integrado | T04, T05 | Cenários ponta a ponta na versão integrada |
| T07 | Atualizar documentação | T06 | Guia e exemplos revisados |

```mermaid
flowchart LR
    A[T01 Regras] --> B[T02 Domínio]
    B --> C[T03 Provedor]
    B --> E[T05 Interface]
    C --> D[T04 API]
    D --> F[T06 Integração]
    E --> F
    F --> G[T07 Documentação]
```

T03 e T05 podem avançar em paralelo se o contrato de T02 estiver estável. T06 aguarda os dois caminhos. Se T03 mudar o contrato, o Octryx deve sinalizar o impacto em T04 e T05 antes de aceitar a integração.

### O que o motor precisa decidir

- Rejeitar dependências circulares e apontar tarefas sem responsável ou sem critério verificável.
- Identificar conflitos de escrita e limites de paralelismo antes de iniciar agentes.
- Escolher quando criar uma worktree gerenciada, qual commit usar como base e quando reutilizar uma worktree preservada.
- Mostrar no fluxo a criação da branch, a preparação do ambiente e a atribuição da sessão.
- Definir como reunir mudanças de branches independentes e validar a versão integrada.
- Distinguir espera por dependência, falta de capacidade, falha técnica e pedido de decisão humana.
- Recuperar o estado após interrupções sem repetir efeitos externos já confirmados.

## 8. Central visual da entrega

A referência visual apresentada na conversa combina uma trilha de progresso, um diagrama da execução, uma área de contexto e uma linha do tempo. A adaptação proposta preserva o terminal em Rust e permite avaliar futuramente uma janela desktop nativa sobre os mesmos dados.

### Duas escalas de navegação

1. **Portfólio.** Ver todas as entregas e projetos, a fila humana, as equipes ativas, as pausas e o histórico. Preservar as funções existentes da [central de execução](central.md).
2. **Entrega.** Abrir um card, acompanhar o plano, selecionar uma subtarefa e inspecionar o trabalho, as evidências ou o terminal responsável.

```text
OCTRYX  /  Projeto fiscal  /  NF-342

[ Fluxo ]  [ Equipe ]  [ Fila 2 ]  [ Evidências ]  [ Atividade ]

Cancelamento de nota fiscal                        4/7 subtarefas
████████████████████░░░░░░░░░░░░░░░                          57%

01 PREPARAR       02 IMPLEMENTAR       03 VALIDAR        04 ENTREGAR

✓ Refinamento                       ┌─ ✓ Testes ─────┐
      ↓                             │                │
✓ Worktree ────── ✓ Código ─────────┼─ ● Revisão ────┼── ○ PR ── ○ CI
                                    │                │
                                    └─ ○ Segurança ──┘

EQUIPE ATIVA                                           3/4 agentes
● Claude  · Opus     Orquestração    Coordenando revisão
● Codex   · GPT      Implementação   T05 · Interface de cancelamento
● Kiro    · Auto     Revisão         T04 · Endpoint da API

ATIVIDADE
10:42:31   T04 · 38 testes passaram
10:42:35   T04 · Revisão iniciada
10:42:41   T05 · Alteração em 3 arquivos
10:42:52   Integração · Aguardando decisão humana

✓ Concluído     ● Executando     ○ Pendente     ! Atenção
```

O percentual representa a fração de subtarefas concluídas. Ele não estima tempo restante. Se o plano mudar, explicar por que o denominador mudou. O diagrama pode mostrar várias verificações paralelas e quais precisam passar para liberar a próxima etapa.

### Ao abrir uma subtarefa

- Objetivo, critérios, dependências e justificativa para bloqueios.
- Função, cliente, perfil, modelo, sessão e processo responsável.
- Branch, worktree, base, revisão submetida, arquivos modificados e diff.
- Checks, resultados, pareceres, pedidos de correção e número da rodada.
- Último sinal, duração, consumo e contexto disponível por sessão, quando observáveis.
- Decisões humanas, histórico de tentativas e acesso explícito ao terminal.

### Como a central sabe o que aconteceu

O daemon deve registrar eventos identificáveis por entrega, run, tarefa, sessão e revisão, conforme aplicável. A tela reconstrói o estado a partir desses registros e consulta o estado atual quando detectar lacunas. Mensagens dos agentes ajudam a explicar o progresso. Operações realizadas, resultados de checks e decisões precisam de confirmação das ferramentas responsáveis.

Na fila, separar aprovação de operação, pergunta nativa no terminal, dúvida de produto, credencial indisponível e falha técnica. Mostrar uma ação apropriada para cada caso. Um período sem sinal, sozinho, não prova que o agente travou.

## 9. Definition of Done e evidências

O projeto escolhe quais condições são obrigatórias por tipo de entrega. Cada critério deve apontar para uma evidência verificável, para a versão avaliada e para quem confirmou o resultado.

| Critério ilustrativo | Forma de comprovar | Responsável |
| --- | --- | --- |
| Uma solicitação repetida não duplica o cancelamento | Teste de idempotência com o mesmo identificador | Implementação e QA |
| Um timeout segue a regra definida no refinamento | Teste com provedor simulado e inspeção do estado persistido | QA |
| A interface informa ao usuário o resultado correto | Cenário ponta a ponta e validação visual | QA ou pessoa responsável |

### Exemplo de painel de validação

| Verificação | Resultado de exemplo |
| --- | --- |
| Critérios de aceite | 5 de 5 com evidência |
| Testes unitários | 42 de 42 passaram |
| Testes de integração | 8 de 8 passaram |
| Formatação e lint | Aprovados |
| Segurança | Aprovada |
| Revisão independente | Aprovada |
| Documentação | Atualizada |
| Pull request | Aberto |
| CI do commit entregue | Em execução |
| Aprovação humana | Pendente |
| Atualização final do board | Aguardando aceite |

Uma revisão aprovada para um commit não cobre automaticamente uma alteração posterior. Quando o código muda, identificar quais resultados precisam ser refeitos. Se o projeto exige validação do mesmo SHA, aplicar essa regra inclusive ao commit de merge. Uma execução avulsa de QA e a validação do commit entregue precisam manter identidades próprias.

### Onde a entrega pode terminar

- Código implementado e revisado.
- PR aberto ou aprovado.
- Merge realizado e verificado.
- Deploy em homologação com validação funcional.
- Deploy em produção com verificação posterior e procedimento de reversão.

A política do projeto define o marco e as autorizações. Ações externas como atualizar cards, enviar alterações, abrir PR, fazer merge, publicar versão ou implantar em um ambiente devem respeitar as permissões e confirmações aplicáveis. Se uma resposta externa se perder, consultar o destino antes de repetir a operação.

## 10. Fechamento e aprendizado

```text
NF-342 · Entrega concluída

Duração                  42 minutos
Agentes utilizados       4
Rodadas de revisão       2
Intervenções humanas     1
Testes adicionados       12

Sugestões para o projeto
+ Registrar a regra de cancelamento confirmada pelo produto
+ Documentar o comportamento do provedor em caso de timeout
+ Reutilizar o procedimento de teste da integração
! Atualizar o diagrama de arquitetura

[ Revisar conhecimento ]    [ Abrir relatório ]
```

O relatório deve ligar o card ao plano, às alterações, às evidências, às decisões e ao marco efetivamente alcançado. Propostas de mudança em documentação, playbook e skills passam por revisão. Uma exceção aprovada em uma entrega não vira permissão permanente.

### Métricas para avaliar o produto

- Tempo entre seleção do card, início da implementação e entrega aceita.
- Tempo de trabalho, espera por dependências e espera por decisões humanas, sem somar períodos paralelos como tempo de parede.
- Critérios de aceite com evidência e frequência de correções por etapa.
- Intervenções humanas por entrega, incluindo quantas poderiam ter sido resolvidas por documentação melhor.
- Retomadas bem-sucedidas, falhas de sincronização e operações duplicadas.
- Consumo por perfil e por tipo de tarefa, indicando quando os dados são parciais.

## 11. O que já existe e o que falta

Levantamento inicial baseado no [README](../README.md), na [arquitetura](architecture.md), nos [workflows por função](workflows.md), na [operação](operacao.md) e na [central atual](central.md).

| Capacidade | Base disponível | Próxima evolução |
| --- | --- | --- |
| Configuração | Global, projeto, perfis, funções e origem dos campos | Diagnóstico de prontidão e montagem guiada da equipe |
| Contexto | Playbook versionado, `/start` e `get_playbook` | Inventário de fontes, lacunas e atualização assistida |
| Planejamento | `/dispatch`, contratos de tarefas e delegação | Entrega ligada ao card, dependências e replanejamento |
| Execução | Sessões, worktrees gerenciadas, sandbox, permissões e checkpoints | Visualização de cada etapa e integração de subtarefas |
| Qualidade | Checks, revisão independente, correções e escalonamento | Rastreabilidade por critério de aceite |
| Git e publicação | Operações de Git e GitHub, autorizações e regras de evidência | Acompanhamento do marco final por projeto |
| Central | Fila, equipe, pausadas, histórico, aprovações e acesso ao terminal | Fluxo por entrega, atividade, contexto e evidências |
| Skills | Instruções do lead e recursos dos clientes | Catálogo portável com versões e escopo |
| Boards | Integrações específicas podem servir de referência | Contrato comum de conectores e sincronização confiável |
| Aprendizado | Eventos, resultados e histórico das tarefas | Relatório de entrega e propostas de atualização do projeto |

A distinção arquitetural mais importante é entre **funções** e **etapas**. O workflow atual controla quais agentes podem executar determinadas ações. A esteira proposta também precisa representar a ordem, as dependências, as condições de avanço e as evidências de conclusão.

## 12. Ondas de implementação propostas

| Onda | Foco | Como demonstrar o resultado |
| --- | --- | --- |
| 1 | Conhecimento e onboarding | Apontar para um repositório, mostrar fontes e lacunas, revisar o diagnóstico e salvar as decisões |
| 2 | Motor de etapas, dependências e evidências | Executar duas subtarefas em paralelo, bloquear a integração até ambas passarem e retomar após interrupção |
| 3 | Skills independentes do harness | Trocar o cliente do lead preservando processo, restrições e contexto |
| 4 | Boards e refinamento | Importar um card, resolver uma dúvida, criar o contrato e sincronizar o estado sem duplicação |
| 5 | Central visual | Abrir uma entrega, navegar pelo fluxo e chegar ao agente ou à evidência de uma etapa |
| 6 | PR, CI, entrega e aceite | Demonstrar o marco final com evidências da revisão certa e decisões registradas |
| 7 | Aprendizado e métricas | Gerar relatório e revisar uma sugestão de melhoria do conhecimento |

### Piloto sugerido no próprio Octryx

Escolher uma melhoria pequena do Octryx com critérios objetivos. Percorrer uma primeira entrega completa usando a infraestrutura existente, mesmo que a entrada inicial seja um card fornecido manualmente. Usar o piloto para validar a sequência antes de ampliar o catálogo de integrações.

- [ ] Registrar o diagnóstico do repositório e identificar quais respostas precisaram de uma pessoa.
- [ ] Selecionar uma tarefa, escrever os critérios e definir o ponto final da entrega.
- [ ] Decompor a tarefa e demonstrar uma dependência entre subtarefas.
- [ ] Mostrar a preparação da worktree, os agentes e o progresso real.
- [ ] Demonstrar uma falha de check, uma correção e uma revisão independente.
- [ ] Pausar, retomar e recuperar as evidências sem repetir trabalho confirmado.
- [ ] Verificar o resultado final e produzir um relatório ligado ao pedido original.

## 13. Decisões para refinar

A primeira rodada de refinamento pode começar pelas cinco primeiras perguntas. As demais orientam a arquitetura e o recorte das ondas seguintes.

| Prioridade | Pergunta | Decisão ou observações |
| --- | --- | --- |
| 1 | Qual é o mínimo para considerar um repositório pronto para uma tarefa de código? | |
| 2 | Qual tarefa real do Octryx usaremos no piloto? | |
| 3 | Em qual marco termina a primeira entrega do piloto? | |
| 4 | Qual board deve ser integrado primeiro e quais ações ele pode receber? | |
| 5 | O desenvolvedor aprova o plano inteiro, apenas riscos específicos ou cada etapa? | |
| 6 | Como representar uma entrega que envolve vários repositórios ou PRs? | |
| 7 | Quais funções são obrigatórias para feature, correção, investigação e release? | |
| 8 | Quais skills são comuns ao Octryx e quais ficam no projeto ou no cliente? | |
| 9 | Quando uma mudança de escopo exige nova aprovação do plano? | |
| 10 | Quais verificações podem rodar em paralelo e quais exigem independência do implementador? | |
| 11 | Quais eventos, métricas e evidências precisam persistir após o fim da run? | |
| 12 | O primeiro fluxo visual deve ser entregue no terminal ou em uma janela nativa? | |
| 13 | Como tratar dados sensíveis, custo e retenção do histórico de entregas? | |

### Notas para a próxima revisão

- **Objetivo da primeira versão:**
- **Fora do escopo inicial:**
- **Exemplos reais de projetos e tarefas:**
- **Regras que nunca podem ser dispensadas:**
- **Decisões que continuam humanas:**
- **O que precisa ser validado com o piloto:**

# Octryx · Plano da esteira de entrega

**[0.12.0-alpha.1 · Pilotos, privacidade e limites do aceite](ondas/0.12.md)**

A primeira entrega é o **Octryx Desktop 0.8**. O operador abre uma janela, entende o que está acontecendo em vários projetos e resolve uma pendência sem procurar o terminal certo. A primeira versão completa da esteira, **1.0**, deverá conduzir uma tarefa real do pedido ao aceite, inclusive depois de uma interrupção.

## Por onde revisar

| Pergunta | Documento |
|---|---|
| O que vamos construir primeiro e o que fica de fora? | [Recorte da 0.8](14-mvp.md) |
| Como dividir o trabalho e verificar cada incremento? | [Ondas da 0.8](ondas/0.8.md) |
| Como coordenar e verificar uma entrega? | [Esteira da 0.11](ondas/0.11.md) |
| Como conectar outro board? | `connectors/README.md` e `docs/esteira/ondas/0.10.md` |
| Quais tarefas estão no monday.com? | [Backlog](15-backlog.md) |
| Como chegaremos à 1.0? | [Roadmap e prioridades](13-roadmap.md) |
| O que foi decidido em cada pergunta? | [Registro de Q1 a Q103](02-decisoes-de-produto.md) |

## Especificações

| Produto e arquitetura | Operação e validação |
|---|---|
| [01 · Visão do produto](01-visao-do-produto.md) | [08 · Segurança e privacidade](08-seguranca-e-privacidade.md) |
| [03 · Arquitetura](03-arquitetura.md) | [09 · Integrações e conectores](09-integracoes.md) |
| [04 · Onboarding e prontidão](04-onboarding.md) | [10 · Desktop e experiência visual](10-desktop.md) |
| [05 · Conhecimento e contexto](05-conhecimento-e-contexto.md) | [11 · Inteligência operacional](11-inteligencia-operacional.md) |
| [06 · Agentes e equipes](06-agentes-e-equipes.md) | [12 · Estratégia de testes](12-estrategia-de-testes.md) |
| [07 · Etapas, conflitos e evidências](07-workflows.md) | [Referência histórica da discussão](../esteira-de-entrega.md) |

## Como interpretar o plano

- **Decisão** identifica uma direção aceita na entrevista. A aprovação de uma ideia não a coloca automaticamente na 0.8.
- **Proposta** identifica um recorte de execução a revisar. A ordem interna das ondas, os códigos locais, as estimativas, os pilotos e os critérios quantitativos ainda podem mudar.
- **Hipótese** exige um experimento antes de virar padrão. Exemplo importante é operar sem uma sessão permanente do lead.
- **Estado atual** está descrito na [arquitetura existente](../architecture.md), na [central de terminal](../central.md) e nos [workflows por função](../workflows.md). Este plano descreve trabalho futuro.

Em caso de divergência com o rascunho inicial, prevalecem as respostas finais. Tauri é a interface principal, monday.com é o primeiro board e a compatibilidade com instalações experimentais antigas pode ser dispensada.

## Acompanhamento

D01 a D12 estão no monday.com. A [candidata local](../../apps/desktop/README.md) cobre as ondas A a E. Consulte os [resultados e limites da 0.8](ondas/0.8.md), incluindo pilotos no Octryx e no projeto piloto.

A [0.9](ondas/0.9.md) começou pela medição de consumo e recuperação de contexto por seção.

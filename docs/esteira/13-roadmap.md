# 13 · Roadmap até a 1.0

| Versão | Resultado para o operador | Prova para avançar | Risco principal |
|---|---|---|---|
| [0.8](14-mvp.md) | Ver projetos e agir pelo Desktop | Resolver uma pendência real, reconciliar com a TUI e reabrir a janela | Ações duplicadas e distribuição Linux |
| 0.9 | Preparar um projeto com o orquestrador | Detectar uma lacuna, corrigir e revalidar somente o necessário | Diagnóstico falso e excesso de contexto |
| 0.10 | Trazer e refinar uma tarefa local ou de um board via conector | Barrar card incompleto, completar critérios e reconciliar alteração externa | Permissões, conflitos e custo de sincronização |
| [0.11](ondas/0.11.md) | Acompanhar uma entrega no grafo | Isolar alterações, coordenar duas tarefas, revisar e ligar provas à revisão | Concorrência e recuperação |
| [0.12 alpha](ondas/0.12.md) | Validar a integração em ambiente de teste | Impedir prova vazia e conferir o checkout após uma pausa | Falso aceite |
| 1.0 | Concluir a jornada em projetos reais | Repetir a jornada abaixo no Octryx e em outro projeto | Lacunas entre componentes |

Priorizar o que desbloqueia a próxima demonstração, reduz risco de perda ou evita operação repetitiva. Avaliar esforço e custo de manter testes antes de promover melhorias opcionais. Cada onda termina com uma versão demonstrável, instruções de uso, evidência de teste e lista de limitações. Dependências de segurança entram antes da capacidade que exige a proteção. Uma onda com falha crítica volta para correção.

## Revisão de escopo após a 0.11

As versões 0.8 a 0.10 descrevem ondas de desenvolvimento incluídas na publicação 0.11. A [matriz da 0.12 alpha](ondas/0.12.md) registra ensaios automatizados. A lista de aceite real continua em aberto. As etapas abaixo são uma proposta de ordem de entrega para as [decisões da entrevista](02-decisoes-de-produto.md). Adiar uma decisão exige revisão explícita do plano.

| Ordem | Entrega | Critério de saída |
| --- | --- | --- |
| 1 | Integridade do aceite (Q1, Q79, Q100) | O lead passa pela prontidão mesmo ao omitir o plano. O consumidor precisa do commit aprovado na sua base. A interface exige uma verificação local autorizada e só reconhece provas com resultados. |
| 2 | [Entrega entre execuções](ondas/entregas.md) (Q36) | Uma identidade de entrega reúne contratos, dependências, reservas e evidências através de execuções. Testar troca de lead e de execução sem duplicar trabalho ou liberar conflitos. Sem um ID de entrega explícito, as dependências ficam na mesma execução. |
| 3 | Dados privados (Q53, Q55, Q56) | Antes de usar dados reais, provar criptografia por padrão, recuperação e revogação do cofre, log bruto desativado por padrão, expiração por categoria e painel de uso de disco. Simular a limpeza e preservar worktrees com alterações. O cache de board cobre apenas parte da retenção. |
| 4 | Contexto do agente (Q23) | Levar a recuperação para Rust, limitar por sessão, escopo e orçamento, testar negativa entre projetos e medir a economia de tokens. A busca Python atual atende o operador. |
| 5 | Política e escopo (Q2, Q10, Q39, Q44, Q72) | Congelar versão da equipe, rigor e modo de autonomia. Exibir tamanho XS a XL e suspender a ampliação de escopo até o replanejamento autorizado. |
| 6 | Pilotos de aceite (Q77, Q103) | Executar uma tarefa real no Octryx e outra em projeto autorizado. Registrar referência do card, revisão Git, checks, decisão do revisor, uso informado, status final e aceite humano. Remover informações privadas dos comprovantes. |

Após os pilotos, comparar o lead permanente e o sob demanda (Q41), calibrar previsões determinísticas sobre o histórico (Q47) e avaliar a integração opcional com AI Memory (Q17). A ordem proposta não autoriza publicar a 1.0 nem remover dados locais.

## Ensaio de aceite da 1.0

- [ ] Instalar, conectar o daemon, configurar perfis, autenticação segura e sandbox de cada cliente.
- [ ] Adicionar repositório, diagnosticar, corrigir lacunas e confirmar a configuração efetiva.
- [ ] Configurar o board, selecionar ou criar uma tarefa, refinar critérios e validar prontidão. Repetir a entrada local sem board.
- [ ] Gerar e simular plano, validar limites e conflitos, preparar worktree e distribuir trabalho.
- [ ] Acompanhar etapas, modelos, agentes, subtarefas e custos. Resolver uma intervenção humana.
- [ ] Pausar, reiniciar e retomar preservando alterações, decisões, orçamento e reservas.
- [ ] Executar checks e revisão independente. Corrigir uma falha, invalidar provas antigas e verificar cada critério.
- [ ] Preparar entrega ou PR conforme a política, atualizar o board com autorização e reconciliar falha de rede.
- [ ] Consultar histórico e evidências, testar isolamento, revogação e retenção, registrar custo e resultado dos pilotos.

## Depois do caminho principal

Reavaliar ClickUp, Windows, navegador, Kanban e editor visual completo conforme demanda e custo de manutenção. V2 ou posterior para modelos auxiliares, embeddings avançados e adaptação automática autorizada. A coleta mínima de métricas começa desde a primeira onda.

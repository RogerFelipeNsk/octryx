# 13 · Roadmap até a 1.0

| Versão | Resultado para o operador | Prova para avançar | Risco principal |
|---|---|---|---|
| [0.8](14-mvp.md) | Ver projetos e agir pelo Desktop | Resolver uma pendência real, reconciliar com a TUI e reabrir a janela | Ações duplicadas e distribuição Linux |
| 0.9 | Preparar um projeto com o orquestrador | Detectar uma lacuna, corrigir e revalidar somente o necessário | Diagnóstico falso e excesso de contexto |
| 0.10 | Trazer e refinar uma tarefa local ou de um board via conector | Barrar card incompleto, completar critérios e reconciliar alteração externa | Permissões, conflitos e custo de sincronização |
| [0.11](ondas/0.11.md) | Acompanhar uma entrega no grafo | Isolar alterações, coordenar duas tarefas, revisar e ligar provas à revisão | Concorrência e recuperação |
| [1.0](ondas/1.0.md) | Concluir a jornada em projetos reais | Repetir a jornada abaixo no Octryx e em outro projeto | Lacunas entre componentes |

Priorizar o que desbloqueia a próxima demonstração, reduz risco de perda ou evita operação repetitiva. Avaliar esforço e custo de manter testes antes de promover melhorias opcionais. Cada onda termina com uma versão demonstrável, instruções de uso, evidência de teste e lista de limitações. Dependências de segurança entram antes da capacidade que exige a proteção. Uma onda com falha crítica volta para correção.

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

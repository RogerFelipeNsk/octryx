# 10 · Octryx Desktop

Tauri 2 abre a interface React e TypeScript em janela própria. A [ponte Rust](03-arquitetura.md) conecta ao daemon local. O uso cotidiano dispensa um servidor HTTP público ou uma aba de navegador.

## Primeira janela · exemplo ilustrativo da 0.8

```text
Octryx     Todos os projetos ▾                     Daemon conectado
Fila 0     Equipe 1     Pausadas 32     Histórico     Configurações

Equipe / projeto piloto                             1 execução ativa
Papel        Cliente     Modelo          Atividade     Último sinal
Lead         Claude      Não informado   Ocupado       há 3 s

Nenhuma pendência exige sua atenção.           Ver 32 pausadas →
```

A fila conta intervenções. Uma execução pode ter várias. Se faltar conexão, mostrar “Dados desatualizados” e horário do último sinal. Preservar o filtro ao abrir e fechar detalhes. Identificadores curtos na lista, completos e copiáveis ao confirmar. Separar projetos homônimos pelo caminho.

Na fila, abrir pedido com origem, política, comando e alvos completos. Aplicar as proteções da [TUI](../central.md). Em Pausadas, mostrar idade, pasta e tarefas abertas. Explicar efeitos de encerrar antes da confirmação. No histórico, distinguir decisão registrada de comando executado.

## Da tarefa ao fluxo visual

Na 0.9, o setup mostra valor efetivo, origem global, compartilhada ou privada e prévia de alteração. Na 0.10 entram lista, detalhes e status externo. Na 0.11 o centro da tela passa a ser o grafo navegável da entrega.

```text
T42 · Corrigir exportação     Board Em andamento     Entrega Em revisão
Worktree ✓ → Implementar ✓ ┬→ Testes ✓          ┬→ Aceite → Preparar PR
                          └→ Revisão em curso  ┘
Orquestrador · perfil e modelo      2 agentes ativos      Contexto 43%
```

Selecionar um nó revela subtarefa, responsável, modelo, tentativas, dependências, consumo, evidências e próxima ação permitida. Explicar bloqueios ao clicar. Usar React Flow com alternativa em lista ordenada. Provar seleção, foco e atualização em grafos grandes. Não inferir progresso de etapas sem eventos.

## Comportamento da janela

- Usar [ícone](../../assets/icon.png), [logo](../../assets/logo.png) e [capa](../../assets/capa.png). Fundo oceânico escuro, ciano para seleção e violeta para atividade. Reservar arte ampla para boas-vindas. Combinar texto, símbolo e cor.
- Garantir teclado, foco visível, zoom, contraste, retorno ao item selecionado e leitura de erros. Evitar deslocar o alvo de um clique ao receber eventos.
- Fechar a janela preserva o daemon. Diferenciar ocultar na bandeja, sair do app e encerrar uma execução. Início com o sistema é opcional. Abrir o app nunca retoma runs por conta própria.
- Notificação discreta por nova pendência, sem payload privado. Ao clicar, revalidar o pedido. Manter a fila acessível quando o sistema negar avisos ou faltar bandeja.
- Avaliar xterm.js em leitura antes de liberar entrada. Testar sequências de controle, colagem, redimensionamento, desconexão e troca de sessão. Manter o acesso atual pelo terminal durante o experimento.

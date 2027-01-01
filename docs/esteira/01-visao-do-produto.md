# 01 · Visão do produto

O desenvolvedor escolhe um objetivo. O Octryx organiza o processo, verifica o que precisa estar pronto, distribui responsabilidades e reúne evidências de que o resultado foi entregue. A equipe pode trocar de agente sem perder a história do trabalho.

## Experiência desejada

1. **Preparar.** Ao abrir uma pasta, o Octryx identifica stack, arquitetura, testes, políticas e documentação. Apresenta lacunas com a respectiva fonte e pergunta apenas o necessário.
2. **Configurar.** O operador confere equipe, permissões, contas, integrações, custos e limites. A simulação indica o que foi verificado e o que depende de um teste real.
3. **Escolher.** A entrada pode ser texto, Markdown ou card. Ao importar um item do monday.com, o usuário vê o estado externo ao lado do estado técnico.
4. **Refinar.** O lead esclarece o objetivo e propõe critérios verificáveis. O núcleo recusa uma implementação sem os pré-requisitos aplicáveis.
5. **Planejar.** O lead decompõe o trabalho. O núcleo encontra conflitos, calcula estimativas e mostra responsáveis e dependências.
6. **Executar.** Cada agente recebe uma tarefa limitada, contexto relevante e uma área de trabalho adequada. O operador intervém pela fila.
7. **Comprovar.** Checks e revisões produzem evidências vinculadas à revisão avaliada. O projeto determina se o compromisso termina em código revisado, PR, merge, homologação ou produção.
8. **Fechar.** O Octryx apresenta o que mudou, comprova o marco e registra pendências externas. Sugestões de conhecimento passam por revisão.

## Exemplo de ponta a ponta

Um card pede para “melhorar o tempo de abertura do relatório”. O diagnóstico encontra uma suíte de desempenho, mas faltam o volume de dados e o tempo aceitável. O lead mostra a medição inicial e pede ao responsável que defina o cenário de aceite. Sem essa decisão, pode investigar o problema, mas não declarar a melhoria concluída.

Após o refinamento, o plano separa consulta, interface e validação integrada. Dois agentes podem avançar se o contrato de dados estiver acordado. O QA reproduz o cenário na versão integrada. O revisor avalia o mesmo commit. Se o marco escolhido for um PR, a entrega só atinge esse marco quando houver uma referência verificável ao PR. Se a atualização do board falhar, a pendência de sincronização permanece visível.

## Critérios de produto

- O operador consegue identificar tarefa, agente, etapa, bloqueio e próxima ação sem reconstruir conversas.
- O trabalho pode atravessar sessões, interrupções e mudanças de cliente.
- A adoção é incremental. Um projeto legado pode investigar e corrigir lacunas antes de estar pronto para mudanças de maior risco.
- O custo de coordenação, contexto e manutenção é mensurável. Uma economia que aumenta regressões exige revisão.

## Eixos independentes

| Eixo | Exemplos | O que controla |
|---|---|---|
| Rigor | Experimental, Standard, Strict, Custom | Evidências e etapas exigidas |
| Acesso | Funções, recursos e permissões temporárias | O que cada identidade pode ler ou executar |
| Autonomia | Assistido, supervisionado, autônomo, AFK | Quando pedir decisões e se pode consumir uma fila autorizada |

O modo supervisionado é o padrão inicial proposto. Uma execução AFK continua sujeita às políticas, ao orçamento e às aprovações humanas aplicáveis. Rigor do processo e perfil de sandbox são configurações distintas.

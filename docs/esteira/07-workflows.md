# 07 · Motor de entrega, conflitos e evidências

Os [workflows atuais](../workflows.md) governam funções e permissões. A evolução acrescenta uma representação explícita da sequência, dos pré-requisitos e das provas que permitem concluir cada etapa.

## Unidade de acompanhamento

Uma entrega tem origem, projeto, objetivo, critérios, marco final, plano versionado, orçamento e histórico. Contém etapas e tarefas. Cada tarefa pode ter várias tentativas e sessões. As runs dão suporte à execução e podem mudar sem criar uma entrega duplicada. Cada evento deve indicar as identidades aplicáveis.

| Contrato | Campos essenciais |
|---|---|
| Entrada | Objetivo, critérios identificados, dependências, base, escopo, recursos, função, referências, verificações e limites |
| Saída | Revisão ou artefato, resultados de ferramentas, critério ligado à evidência, riscos, decisões, mudanças de conhecimento e próximo passo |

Dados que o núcleo consegue observar são preenchidos ou verificados por ele. Uma resposta textual do agente pode justificar uma escolha, sem substituir um resultado de teste.

## Planejamento e agendamento

1. Avaliar tamanho XS a XL por responsabilidades, critérios, domínios, dependências, risco e contexto. Agrupar atividades triviais relacionadas. Decompor trabalhos grandes até obter resultados coerentes e verificáveis.
2. Validar referências, ciclos e responsáveis. Projetar o plano como um grafo de dependências. Exibir dependências, conflitos e motivo de espera por nó.
3. Comparar caminhos, símbolos, contratos públicos, migrations, tabelas, portas, ambientes e capacidade. Trabalho independente pode avançar. Escritas incompatíveis aguardam reserva. Suspeita de conflito semântico exige análise.
4. Registrar recurso, proprietário, modo de acesso e validade. Antes de reaproveitar uma reserva vencida, conferir se o agente anterior ainda escreve. Reconciliar reservas após queda.
5. Reservar capacidade, preparar worktree e registrar o commit base. Liberar tarefas dependentes apenas quando a evidência exigida estiver disponível.
6. Se o escopo crescer, preservar alterações, mostrar o conflito e propor divisão, nova base ou replanejamento. Solicitar autorização para mudar o contrato.
7. Em falha, enviar feedback direcionado. Impor limites por tentativa, sessão, tarefa e entrega. Uma nova sessão não zera o consumo acumulado.

### Exemplo de conflito

T01 altera autenticação e T02 altera cadastro. Ambas escrevem em `user.go`. T03 gera um relatório independente. O agendador libera T01 e T03, registra por que T02 aguarda e reavalia o contrato de T02 quando T01 terminar. Worktrees distintas evitam sobrescrita local direta, mas não garantem integração sem conflito.

## Evidência e encerramento

Cada critério deve ter uma prova aplicável à revisão avaliada. Checks obrigatórios, revisão independente, autorização humana, PR, CI e validação posterior dependem do marco configurado. Uma mudança de commit invalida os resultados vinculados ao SHA anterior quando a política exige o mesmo SHA. Testar também o resultado da integração de branches distintas.

Uma etapa pode estar aguardando, pronta, em execução, bloqueada, em correção, concluída ou cancelada. A projeção deve preservar a causa da transição. Uma entrega local já aceita pode manter pendência de sincronização com o board.

Começar por um fluxo simples de correção. Generalizar depois para feature, investigação, refatoração, hotfix, revisão, segurança, documentação, migration e release. O modo AFK depende das mesmas verificações e de uma fila explicitamente autorizada.

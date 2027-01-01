# R11 · Acompanhar uma entrega entre execuções

Uma entrega agrupa os contratos e as provas de um projeto por um identificador estável. O daemon reconstrói a visão pelos eventos persistidos. Uma nova execução pode consumir uma tarefa aprovada em outra execução sem refazer a revisão.

## Criar e consultar

Na delegação pelo Desktop, escolha uma execução ativa, preencha **ID da entrega** e revise o contrato. Use de 1 a 64 caracteres ASCII. Comece com letra ou número e use apenas letras, números, hífen e sublinhado. Por exemplo, use `fatura-7` para incluir a implementação e a integração no mesmo plano. Sem ID, a tarefa permanece restrita à execução.

Em **Execução**, clique em **Abrir entrega** na tarefa ou informe o ID e escolha **Ver entrega**. A tarefa selecionada mostra sua execução de origem. **Só esta execução** remove o filtro por entrega. A equipe e os contadores de consumo são os da execução selecionada, mesmo quando o grafo reúne várias.

Na CLI, após validar e iniciar um rascunho, confira a prévia e só então confirme com o hash retornado. Adapte os caminhos, os IDs e o comando ao seu projeto.

```sh
octryx board --versao 3 delegar ID_DO_RASCUNHO --run RUN_A \
  --entrega fatura-7 --permitir 'src/**' --check 'cargo test'
octryx task plano RUN_B --entrega fatura-7
```

Para criar a segunda tarefa na RUN_B, use outro rascunho, o mesmo ID de entrega e `--depende ID_DA_PRIMEIRA_TAREFA`. Para contratos JSON, informe `delivery.id` e `delivery.depends_on`. O campo `delivery.id` não é o ID da tarefa nem o ID de um board.

## Limites e garantias

- O projeto é identificado pelo diretório de trabalho da execução registrado pelo daemon. O mesmo ID em um segundo projeto não concede acesso. Clones em diretórios diferentes não compartilham a entrega.
- Uma dependência exige a mesma entrega e o mesmo projeto. A tarefa consumidora aguarda revisão e resultados válidos. O checkout precisa conter o commit aprovado. A integração continua explícita.
- Trocar a execução não altera o identificador da tarefa criada a partir do mesmo rascunho na mesma entrega. Uma nova confirmação não cria uma segunda cópia. Trocar a execução invalida o hash da prévia.
- Encerrar uma execução não transfere uma tarefa em andamento para outro worker. Tarefas não terminais que já reservaram recursos continuam protegidas. Confira o estado da tarefa antes de cancelar trabalho abandonado.
- A entrega passa a existir com o primeiro contrato. Um ID sem tarefas devolve uma lista vazia. Edição de metadados próprios, orçamento agregado e migração de tarefas entre execuções ficam pendentes.

## Verificar

`cargo test --locked -p octryxd --test run_resume_end_tests` cobre isolamento, reservas e dependências. O [piloto de integração](0.12.md) repete o fluxo com o mesmo ID em dois projetos, reinicia o daemon, encerra a execução original e consulta os contratos pela execução seguinte. Os clientes de IA continuam simulados.

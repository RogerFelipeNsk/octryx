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

- Quando existe `octryx/projeto.toml` (neste repositório, `id = "octryx-450246a6d620"`), o projeto é identificado por esse ID versionado; a pasta `octryx/` é protegida contra escrita por workers. Dois clones com o mesmo ID compartilham entregas no daemon e o board local (rascunhos, cards e delegação) somente após confirmação humana na CLI (`octryx projeto vincular [--confirmar]` exige terminal humano fora de sessões e do sandbox via `require_human()`; `octryx projeto status` não exige), sem migrar nem apagar dados existentes. No board local, a pasta já vinculada continua no compartilhado mesmo em uma branch sem o arquivo (só sai se declarar outro ID; se `projects.json` não puder ser lido, a pasta sem estado próprio recebe erro sem criar novo estado e a pasta com estado próprio abre o seu com `aviso`). As entregas no daemon continuam dependendo de `octryx/projeto.toml`.
- Para pasta nunca vinculada sem `octryx/projeto.toml`, vale o comportamento por pasta: a identidade fica restrita ao diretório de trabalho da execução registrado pelo daemon.
- Um clone sem vínculo confirmado permanece isolado e recebe `aviso` orientando rodar `octryx projeto vincular`. O mesmo ID em um segundo projeto sem vínculo confirmado não concede acesso.
- Se dois clones vinculados já tinham estado próprio de board (`state.v1`), cada um continua vendo o seu e recebe `aviso` dizendo que o board não está compartilhado (nenhum estado é apagado, movido ou reescrito). A credencial do board continua sendo de cada pasta.
- Uma dependência exige a mesma entrega e o mesmo projeto. A tarefa consumidora aguarda revisão e resultados válidos. O checkout precisa conter o commit aprovado. A integração continua explícita.
- Trocar a execução não altera o identificador da tarefa criada a partir do mesmo rascunho na mesma entrega. Uma nova confirmação não cria uma segunda cópia. Trocar a execução invalida o hash da prévia.
- Encerrar uma execução não transfere uma tarefa em andamento para outro worker. Tarefas não terminais que já reservaram recursos continuam protegidas. Confira o estado da tarefa antes de cancelar trabalho abandonado.
- A entrega passa a existir com o primeiro contrato. Um ID sem tarefas devolve uma lista vazia. Edição de metadados próprios, orçamento agregado e migração de tarefas entre execuções ficam pendentes.

## Verificar

`cargo test --locked -p octryxd --test run_resume_end_tests` cobre isolamento, reservas e dependências. O [piloto de integração](0.12.md) repete o fluxo com o mesmo ID em dois projetos, reinicia o daemon, encerra a execução original e consulta os contratos pela execução seguinte. As [evidências e limites da onda 0.12](0.12.md#evidências) registram as rodadas fora do sandbox em 2027-01-01 no macOS sobre `8297ef7`, que cobrem a T2b e a T5, mas não a tarefa `w012-t6-board-vinculo-estavel`, Linux nem clientes de IA reais.

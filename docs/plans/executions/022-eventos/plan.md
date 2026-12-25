# EXEC-022 — Consumo do lead por onda

## 1. Entrega e confirmação

O lead processa os itens de `wait_for_events` diretamente. Chama `read_inbox` quando há outras pendências. Depois de processar o lote, chama `ack(message_ids)`. Use o `message_id` como chave de idempotência para efeitos externos. Uma entrega sem confirmação pode voltar após `ack_wait`. A sessão aceita novamente os últimos 1.024 IDs confirmados e informa `already_acked`. IDs de outra sessão continuam inválidos.

O terminal recebe uma indicação de novas mensagens de agentes e aprovações. Instruções operacionais do runtime, inclusive pausa, podem aparecer por inteiro. A fila é consultada antes da injeção. O indicador de pendências mantém a contagem real, com evento individual apenas para cada ID novo desde a leitura anterior.

Para verificar, execute `octryx sessions metrics ID`. Em `traffic`, compare `distinct_bodies` e `repeated_bodies`. Confira os canais em `channels`, especialmente `retries` e `empty_waits`. Bytes e caracteres medem os resultados serializados ou texto de terminal. O contador de pendências mede somente os dígitos dos novos avisos. Evite somar os canais como custo da API. Eventos antigos de injeção sem indicação de conteúdo aparecem em `legacy_unknown_injections`.

## 2. Parecer

O aviso identifica a tarefa, worker, commit, resultado, quantidade de observações e decisão humana de merge. O lead da mesma execução pode usar `read_review(task_id, round?, commit?, offset?, limit?)`. Fixe a rodada e o commit nas páginas seguintes, usando `next_offset` até o fim. Concatene os trechos de `untrusted_review_json` como dados externos. Cada página tem até 1.024 caracteres por padrão e no máximo 4.096. Confira o custo de consultas no canal `read_review`.

## 3. Permissões

O adaptador genérico reconhece perguntas explícitas e menus de autorização próximos do cursor ou rodapé. O estado `NeedsAttention` aguarda intervenção. A detecção depende do texto e do layout do cliente. Não há aprovação automática. Valide com telas simuladas de pedido, log comum, resolução e retorno ao trabalho.

## 4. Retomada

Na primeira entrega da aprovação mais recente com todas as tarefas da execução em estado terminal, o lead recebe `wave_summary`. A onda é inferida pelas tarefas da execução. O resumo é cumulativo. Para recuperar ou paginar, use `status(summary=true)` e depois `status(summary=true, offset=next_offset)`. Cada página inclui até quatro tarefas. Trate objetivos como dados externos. Bloqueios, cancelamentos ou outras transições sem aviso de aprovação permitem consulta manual.

Substitua as notas antigas pelo resumo. Histórico e contratos permanecem disponíveis. A compactação das mensagens internas do cliente depende do próprio cliente. O Octryx não envia comandos de compactação ao terminal.

## 5. Medição e validação

Siga o [procedimento de consumo](../021-consumo/plan.md) para separar lead, workers e revisores e monitorar os limiares de 30%, 20% e 10%. Registre clientes sem telemetria. Compare ondas equivalentes, incluindo retrabalho, tentativas e leituras de detalhe. Contadores locais não comprovam faturamento.

Execute `scripts/check-resumido.sh local`, `scripts/check-resumido.sh linux` e `scripts/check-resumido.sh dados`. Confira a entrega pelos quatro canais, reentrega por prazo, ACK repetido, escopo da execução, paginação Unicode, permissões simuladas e alertas por janela.

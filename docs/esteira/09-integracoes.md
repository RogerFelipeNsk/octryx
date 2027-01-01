# 09 · Integrações

## Duas entregas distintas

O time acompanha a evolução do Octryx no monday.com. Na 0.10, cada projeto pode usar um conector de board por API. O contrato comum cobre identidade, paginação, leitura e publicação opcional de status. Consulte `connectors/README.md` e `docs/esteira/ondas/0.10.md` para os recursos já disponíveis e os limites da alpha. O ClickUp da empresa terá configuração, identidade, cache e testes separados, em fase posterior.

## Caminho do usuário

1. Selecionar provedor e identidade, conectar pelo [cofre](08-seguranca-e-privacidade.md) e testar leitura. Mostrar conta, escopo concedido e limitações. A interface recebe somente metadados e uma referência opaca.
2. Escolher board e grupo por projeto. Mapear identificador, título, descrição, critérios, responsável e status pelos IDs da origem. Detectar colunas ausentes e permitir fornecer os dados localmente.
3. Abrir lista e detalhes, importar uma revisão e preencher lacunas. Tratar instruções em cards e anexos como dados externos. Submeter a tarefa à [validação](04-onboarding.md) mesmo se estiver marcada como pronta.
4. Exibir lado a lado o estado externo, o estado da entrega e a última sincronização bem-sucedida. Exemplo possível é um card “Em andamento” com a entrega “Bloqueada por critério ausente”.
5. Habilitar escrita separadamente. Mostrar destino e diferenças antes de publicar status, evidências ou link de PR. Revalidar a revisão de origem. Conflito exige escolha explícita. Registrar a confirmação remota.

## Atualização de baixo custo

Começar com leitura sob demanda e cache local isolado por conta, board e projeto. Compartilhar consultas entre janelas. Com acompanhamento ativo, consultar só os campos necessários, paginar e aproveitar revisões ou cursores quando o conector comprovar suporte. Reduzir a frequência em repouso, respeitar limites e aplicar espera crescente com variação nas falhas. Suspender consultas sem projetos acompanhados. Medir chamadas por hora ativa e ociosa, bytes e defasagem. Nenhuma IA para sincronizar.

Persistir o progresso após aplicar cada lote. Deduplicar por origem, item e revisão. Fazer reconciliação limitada quando faltar evento ou houver remoção, distinguindo perda de acesso de exclusão. Avaliar webhooks depois, se houver infraestrutura autorizada. Preservar operação local offline e marcar dados antigos.

Em caso de resposta perdida a uma escrita, consultar o destino antes de repetir. Vincular ação local ao resultado remoto para evitar ciclos. Se o resultado permanecer ambíguo, pedir reconciliação. Validar contratos e limites reais do provedor ao implementar. Usar simulador para duplicação, limite de requisições, expiração, indisponibilidade e edição concorrente.

# EXEC-021 — Medir o consumo da orquestração

O piloto compara o volume de tokens por entrega aceita e mantém a cobertura dos testes. As ferramentas rodam no ambiente de desenvolvimento com Python 3.9 ou posterior e Bash. O Octryx instalado continua independente dessas ferramentas.

## Onda 0 · Definir a referência

Escolha três pares de tarefas equivalentes antes de analisar números. Em cada par, fixe tipo de mudança, módulos, modelo, esforço, critérios de aceite e verificações. Registre ambiente e revisão localmente. Se não houver referência completa, colete uma tarefa normal como referência para a próxima tarefa comparável.

Inicie a medição no terminal do orquestrador. Anote o instante de corte para consultar a mesma onda depois.

```sh
inicio=$(date -u +%Y-%m-%dT%H:%M:%SZ)
python3 scripts/consumo.py onda --inicio "$inicio"
python3 scripts/consumo.py onda --inicio "$inicio" --vigiar
```

A descoberta automática procura somente o arquivo da conversa indicada em `CODEX_THREAD_ID`, dentro de `CODEX_HOME/sessions` ou `~/.codex/sessions`. Em outro terminal, use o caminho explícito com `--sessao`. A integração lê o formato JSONL local do Codex e depende da disponibilidade dos registros `session_meta` e `token_count`. O formato pode variar conforme o cliente.

## Onda 1 · Um responsável

Para uma tarefa pequena, implemente diretamente. Em trabalho delegado, envie o [contrato curto](prompt.md) em contexto novo. O orquestrador revisa o diff, registra a evidência e devolve falhas específicas ao responsável. Evite duplicar a implementação.

O monitor consulta novos registros a cada 30 segundos. Ele imprime JSON na primeira leitura, nas mudanças de faixa, no reinício de uma janela ou na mudança dos avisos. Encerra ao atingir 10% ou ao receber Ctrl+C. Use `--vigiar --continuo` para acompanhar também as próximas janelas. Supervisione a saída no terminal. O script não controla o agendador nem envia mensagens externas.

| Saldo mais baixo observado | Ação do orquestrador |
| --- | --- |
| Acima de 30% nas duas janelas | Um responsável por padrão, até dois agentes simultâneos se os arquivos e as tarefas forem independentes |
| Acima de 20% até 30%, ou acima de 30% com só uma janela disponível | Uma frente, priorizando a integração |
| Acima de 10% até 20% | Evitar novas frentes e preparar a retomada |
| Até 10% | Avisar o usuário, consolidar a retomada e evitar novas delegações |
| Indisponível | Registrar a lacuna e usar contagens de ferramentas e tempo em separado |

O campo `modo` passa por `normal`, `economia`, `retomada` e `alerta`. A partir de 20% de saldo restante, zero em `max_agentes_simultaneos` indica que nenhuma nova frente deve começar. O monitor guarda em memória a faixa mais grave já avisada por janela (`primary` ou `secondary`, com o respectivo `resets_at`). Se várias faixas forem atingidas na mesma leitura, só a mais grave gera aviso e as demais ficam registradas. O campo `alerta` identifica a faixa e as janelas que geraram o aviso. Oscilações e falta temporária de dados não repetem o aviso. Um novo reinício informado rearma a janela. Sem data de reinício, a deduplicação vale até encerrar o monitor. Cada execução independente começa sem memória dos avisos anteriores.

Consulte a data da última leitura. Uma janela já expirada fica fora da decisão. Os saldos são compartilhados com outras atividades da conta. Um contexto ocupado em 70% pede um resumo de retomada mesmo quando há cota suficiente.

## Onda 2 · Consolidar sem duplicar

Para contabilizar filhos diretos com contadores individuais, passe um `--agente` por arquivo. Inclua todos os participantes, mesmo se uma tentativa falhou. A descoberta automática do arquivo principal não enumera os agentes. Se o provedor já inclui os filhos no total, use apenas a sessão principal com `--agregado`.

```sh
fim=$(date -u +%Y-%m-%dT%H:%M:%SZ)
python3 scripts/consumo.py onda --inicio "$inicio" --fim "$fim" \
  --sessao "$ORQUESTRADOR" --agente "$AGENTE"
```

### Medição por papel e cliente

A raiz é o `lead` por padrão. Para medir uma tentativa isolada, use `--sessao "$TENTATIVA" --papel revisor`. Para uma onda inteira, passe um arquivo por sessão ou tentativa, inclusive as que falharam. `--agente` exige um worker filho direto. `--worker` e `--revisor` também aceitam arquivos independentes sem pai. Confira a associação à onda antes de incluí-los. Um pai divergente ou um ID repetido invalida a medição.

```sh
python3 scripts/consumo.py onda --sessao "$ORQUESTRADOR" --worker "$WORKER" \
  --revisor "$TENTATIVA_1" --revisor "$TENTATIVA_2" --sem-telemetria worker claude
```

A lista `sessoes` segue a ordem raiz, agentes diretos, workers explícitos, revisores e participantes sem telemetria. Dentro de cada grupo vale a ordem dos argumentos. `tentativa` numera revisores nessa lista a partir de 1. O script lê somente JSONL do Codex com contadores em `token_count.info.total_token_usage`. Para cada participante sem fonte compatível use `--sem-telemetria PAPEL CLIENTE` com um nome curto público em minúsculas. O campo `cobertura` conta sessões informadas e medidas por cliente. Sessões omitidas não entram nessa conta.

Sem contadores completos, `origem` indica `indisponivel`, o total e o volume do papel afetado ficam nulos. `volume_por_papel` preserva os demais totais medidos e deixa nulos papéis ausentes. Com `--agregado` apenas o total da raiz fica disponível, sem atribuição por papel. Não combine esse modo com outros participantes.

A leitura inclui os instantes inicial e final. A base é a última amostra anterior ao início ou zero para uma sessão nova. Use arquivos completos e evite cortes sobre uma amostra compartilhada por dois intervalos. Contadores que regridem ou ausência de amostras deixam o volume inconclusivo. Confira se o histórico cobre todo o intervalo.

O volume soma as diferenças de entrada sem cache e saída. A entrada em cache aparece à parte e já está incluída na entrada bruta do Codex. A saída já contabiliza o raciocínio. Essa métrica não estima preço. A primeira entrada da onda pode pertencer a uma sessão já existente. Para verificar a meta inicial de 20 mil tokens por agente, inclua o início da sessão. Ao ultrapassar 60 mil caracteres de retornos na raiz, revise logs repetidos.

### Validação com logs curtos

```sh
scripts/check-resumido.sh local
scripts/check-resumido.sh linux
scripts/check-resumido.sh dados
```

Cada comando preserva o código de saída da verificação original. O resumo informa o caminho do arquivo temporário privado, as contagens disponíveis e a primeira linha de diagnóstico reconhecida. Consulte somente o trecho necessário e remova o log após a análise. Aguarde o CI com um processo de acompanhamento por execução. Em caso de mudança do commit, valide o novo conteúdo.

## Onda 3 · Avaliar o piloto

Use o [exemplo sintético](pares.exemplo.json) como modelo e mantenha os dados reais fora da árvore versionada. Para cada etapa, some o volume de todas as tentativas até o aceite. Conte os segundos ativos de ponta a ponta sem somar tempos sobrepostos dos agentes e sem incluir a espera pelo CI. Documente as exclusões. Os campos de qualidade são declarações do responsável, verificadas contra as evidências da tarefa.

```sh
python3 scripts/consumo.py avaliar docs/plans/executions/021-consumo/pares.exemplo.json
```

O avaliador divide volume e tempo pelos aceites de cada etapa e compara piloto e referência de cada par. Uma economia negativa indica aumento de consumo. Sem três pares completos e comparáveis, o resultado é inconclusivo. Um par sem entrega aceita deve acumular os custos antes da próxima tentativa.

## Onda 4 · Decidir

Aprovar somente com redução mediana de pelo menos 30%, aumento mediano do tempo ativo de até 20%, verificações obrigatórias verdes e nenhuma rodada adicional por contexto omitido. Examinar também os resultados individuais. Se houver regressão, identificar o motivo e repetir a comparação afetada, preservando a evidência anterior.

O CI testa o procedimento com dados sintéticos. A conclusão sobre a economia real depende de três pares medidos. Manter históricos, prompts, logs e identificadores pessoais fora do PR. Os scripts locais não iniciam clientes autenticados.

# Diagnóstico de continuidade do Kiro

## Evidências e limites

Consulta local somente de leitura em 28/12/2026. Os binários consultados antes da atualização informaram Octryx 0.5.0 e Kiro CLI 3.14.0. Não há confirmação das versões de 26/12. Os tempos abaixo são UTC. A investigação usa metadados e comparações locais dos itens de revisão, sem publicar logs, conteúdo de trabalho ou identificadores.

| Janela de 28/12 | Worker A | Worker B |
| --- | ---: | ---: |
| 04:39–04:44 | 305,8 s | 307,1 s |
| 04:47–05:03 | 927,0 s | 926,5 s |
| 05:07–05:12 | 306,2 s | 305,6 s |

Cada número mede a distância entre duas decisões consecutivas. As três janelas somam aproximadamente 25 min 40 s por worker, com sobreposição. Todas as decisões nas pontas foram permissões. Houve ainda um intervalo de 310,3 s no worker A antes dessas janelas. Os tempos não medem duração de ferramenta ou ociosidade.

| Hipótese | Resultado |
| --- | --- |
| Aprovação ou retry de 300 s | A espera por aprovação exige uma solicitação. O retry de revisão ocorre depois da submissão. A janela central precedeu a primeira entrega. A periodicidade sozinha não identifica um timer. |
| Bloqueio global do daemon | Na janela central houve 24 lotes e duas entregas de mensagens ao lead. O daemon continuou processando eventos. Um bloqueio parcial continua possível. |
| Hook, MCP e PTY | Dois clientes simulados progrediram de forma independente. A amostra histórica não marca a entrada, o envio da resposta e os limites de ferramenta. Não é possível localizar os intervalos antigos nessas camadas. |
| Rede, modelo ou limite compartilhado | Não há evento confiável de retry, resposta do serviço ou medição de rede nessas janelas. O teste local não usa o provedor. A causa permanece em aberto. |
| Encerramento do daemon | Reproduzida uma espera de 301,07 s ao desligar com aprovação pendente. O daemon aguardava o cliente antes de cancelar a fila. O teste corrigido exige encerramento em até 8 s. Esse cenário não explica decisões permitidas durante operação normal. |

## Saída e espera humana

No caso principal, após o retorno do OSC houve duas decisões permitidas, transições rápidas de tela e saída 0 sem entrega. O código de saída não indica quem fechou a sessão. Nos outros casos, há também retomada detectada pela tela. Não há evidência suficiente para distinguir intenção do operador, encerramento pelo cliente ou EOF. O teste de detach mantém o processo vivo. Nenhum desses sinais prova perda de arquivos.

O detector genérico podia emitir ociosidade ao receber silêncio prolongado. No supervisor, a verificação normal ocorre após 800 ms, antes dos 2 s configurados pelo adaptador. O teste direto reproduziu o risco do detector, mas o teste com o daemon não reproduziu um atraso de 5 ou 15 minutos. Um turno explícito agora prevalece sobre silêncio e prompt antigo.

Em 26/12, a rodada de 45 min terminou às 22:36:12. A espera iniciada às 21:56:30 ocupou 39 min 42 s. A fila de aprovação interna já descontava espera. A espera indicada pelo terminal não abria esse intervalo. O novo teste usa relógio virtual para esgotar o limite cumulativo e verificar bloqueio, recuperação humana e ausência de submissão.

## Revisão

O detector antigo comparava arquivo e critério e escalava qualquer mudança de problema ou sugestão. Também interpretava ausência em uma revisão como aceite. Na primeira comparação que disparou a regra de concorrência, os dois itens pediam acréscimo de testes no critério 2. Na comparação do replay, o segundo item do critério 1 mencionava o handler HTTP, ausente do primeiro. As sugestões mudaram, sem evidência de ordem inversa sobre o mesmo alvo. O detector agora compara todos os pares da mesma chave entre rodadas adjacentes e exige negação, verbos opostos sobre o mesmo alvo ou alternativas explicitamente incompatíveis. A comparação é lexical e pode deixar de reconhecer paráfrases.

## Reprodução sem provedor

Execute na raiz do repositório.

```sh
cargo build --workspace
cargo test -p octryx-adapters --lib two_virtual_turns
cargo test -p octryxd --test kiro_tests -- --nocapture
cargo test -p octryxd --test turn_failure_tests kiro_exit
cargo test -p octryxd --lib repeated_terminal_wait
cargo test -p octryxd --lib oscillation_tests
cargo test -p octryxd --test guardrails_and_stop_tests oscillation
```

O controle direto usa dois filhos de shell em PTYs, sem daemon, e fragmenta OSC 7501. Uma negativa simulada termina enquanto o outro filho aguarda. Desanexar preserva ambos. A variante com daemon usa dois processos simulando o CLI, hooks gerados, aprovação pendente e avanço virtual de 306, 927 e 306 s. Também rodamos o mesmo corpo do turno em outro par direto, trocando o transporte de hook por uma barreira local. O worker rápido terminou com o lento ainda pendente nas duas variantes. Uma amostra levou 64 ms no controle e 127 ms com daemon, da liberação até observar o arquivo de conclusão. Inclui processos auxiliares e sondagem a cada 20 ms. Uma amostra não estima o custo médio nem a causa das lacunas históricas. Em uma execução no macOS o hook permitido levou 11 ms desde a entrada até o envio, com decisão em 1 ms e escrita abaixo da resolução de 1 ms. São observações de uma execução sintética, sem limite de latência imposto.

Um teste adicional reproduziu a perda do primeiro sinal de atividade após um hook de parada. O filtro interno ainda considerava o terminal ocupado e descartava a mudança. Um único filtro agora recebe todos os sinais. O teste cobre também o término por OSC após a volta ao trabalho.

Antes da correção a saída sem commit deixava a tarefa em andamento e a saída com commit imediatamente antes do encerramento produzia zero submissões. Agora a primeira bloqueia com um aviso e a segunda submete uma vez. Se os checks falharem após a saída, o feedback bloqueia a rodada sem criar outro worker. Veja o [guia de operação](operacao.md) para interpretar as marcas.

Veja também a [retrospectiva da 0.6.0](retrospectiva-0.6.0.md) para a sequência de retomada, riscos pendentes e critérios de prevenção.

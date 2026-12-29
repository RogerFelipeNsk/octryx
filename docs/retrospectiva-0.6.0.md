# Retrospectiva operacional do Octryx em 28/12/2026

A troca de lead e a atualização foram concluídas. O principal risco remanescente é perder a capacidade de explicar o que aconteceu entre duas decisões de ferramenta. A versão instalada é a 0.6.0, tanto no CLI quanto no daemon. As correções em `fix/kiro-continuity` ainda precisam de publicação e validação no ambiente de uso.

## O que aconteceu na retomada

A saída do lead disparou pausa automática duas vezes. O registro informa a saída, sem indicar quem a provocou. Tempos UTC com precisão de décimos de segundo nas durações.

| Transição | Primeira vez | Segunda vez |
| --- | --- | --- |
| Início da pausa | 05:58:11 | 06:04:12 |
| Checkpoint pronto | 06:00:13 | 06:06:16 |
| Tempo em PAUSING | 121,7 s | 124,8 s |
| Tempo em RESUMING | 10,2 s | 10,6 s |

O projeto configurava 120 s de tolerância para passagem de contexto. Em `runs.rs`, a pausa pode aguardar respostas e revisões antes de fechar sessões e criar checkpoints. Os tempos são compatíveis com essa espera. Faltam medições por fase para atribuir o tempo a um worker, uma revisão ou ao Git.

A primeira retomada abriu o Codex em outra janela. Isso ocupou a run que o operador tentava retomar no terminal original. O erro RPC era a proteção contra dois leads. Depois que esse Codex saiu, a indicação anterior de attach ficou obsoleta. A segunda retomada foi feita no terminal escolhido pelo operador. Foi confirmado um cliente conectado ao Codex com sandbox e o operador confirmou acesso. Isso valida acesso à run, sem provar que o Codex recebeu todo o histórico nativo do Claude.

| Estado observado agora | Ação |
| --- | --- |
| ACTIVE com o lead desejado | Consultar `octryx --json runs --all` e `octryx sessions`. Usar `octryx attach ID_DA_SESSAO_ATUAL`. |
| ACTIVE com outro lead | Se a troca foi decidida pelo humano, usar `octryx pause ID_DA_RUN` e aguardar PAUSED. |
| PAUSING ou RESUMING | Acompanhar a transição. Consultar de novo o estado e o ID do lead antes de conectar. |
| PAUSED | No terminal escolhido e na pasta do projeto, executar uma vez `octryx codex --resume ID_DA_RUN`. |

## Avaliação por incidente antes das ondas corretivas

| Objetivo | Resultado verificado | Risco que permanece |
| --- | --- | --- |
| Atualizar preservando trabalho | O daemon 0.5.0 segurava o lock sem sessões vivas. O encerramento controlado permitiu a atualização e preservou as 32 runs pausadas. O teste isolado valida o instalador. | A branch melhora a mensagem. Ainda falta um encerramento seguro condicionado à ausência de sessões, sem corrida com um novo spawn. O comando global de parada encerra todas as sessões. |
| Renovar login do Claude sem abrir o sandbox | A 0.6.0 identifica o sinal do Chaves e orienta renovar diretamente no Claude fora do Octryx. | O aviso não demonstra que o Chaves estava desbloqueado nem que houve renovação bem-sucedida. Validar nova sessão protegida após renovação. |
| Reduzir atrito de permissões | A 0.6.0 inclui avisos ao lead, diretório temporário por sessão Kiro e diagnóstico agregado. | Aumento anterior da janela de aprovação para 300 s não demonstra redução de espera. Medir por origem e separar política, terminal, sistema operacional e provedor. |
| Localizar os intervalos simultâneos | As janelas históricas foram confirmadas. A simulação demonstrou progresso independente e encontrou um bloqueio ao desligar, corrigido na branch. | Não foi reproduzido o atraso operacional. Os dois controles usam cargas diferentes. Faltam sinais de rede, retries e leitura pelo cliente. |
| Evitar tarefa órfã | Na branch, saída limpa sem entrega bloqueia e avisa uma vez. Com commit pendente há uma submissão pelos checks normais. A devolução após saída também bloqueia. | Falta testar queda do daemon durante a reconciliação e disputa com submissão explícita em trânsito. Retomar a tarefa manualmente volta a IN_PROGRESS sem criar worker. Conferir o responsável após retomar. |
| Preservar tempo de execução | Na branch, o tempo de atenção do Kiro é descontado e há teto acumulado de 24 h por sessão. Silêncio em busy gera aviso separado. | O limite total desconta pausas. O teto do terminal é volátil por sessão. Falta um prazo absoluto persistente por tarefa que sobreviva a retomadas. |
| Evitar escalada indevida | Na branch, cobertura nova e mudança de camada deixaram de bastar para escalada. Instruções contrárias no mesmo alvo continuam cobertas. | A comparação é lexical e adjacente. Pode perder paráfrases e confundir alternativas nomeadas. Não houve reprocessamento de todos os vereditos históricos. |

O diagnóstico local de permissões encontrou, em uma janela móvel de 2.000 eventos, dois sinais do Chaves, dois sinais OSC e duas expirações. O recorte abrange várias runs. Contagens não representam incidentes únicos, taxas nem causalidade. Não há base comparável para declarar melhora percentual.

## Ondas corretivas locais

| Onda | Entrega | Evidência e limite |
| --- | --- | --- |
| 1. Reconexão e atualização | `attach --run`, mensagens distintas nas transições e diagnóstico de dois locks em `update --check` | Testes de lead vivo, ID ausente, pausa e lock de dados ou executável. A troca mantém o bloqueio obrigatório e não desliga o daemon automaticamente. |
| 2. Continuidade e tempo | Um filtro de estado, conclusão OSC, teto absoluto por época da tarefa, resumo persistente do silêncio, controle direto comparável | O teste de novo turno falhava após o stop. O cálculo de tempo reproduz 318 s ativos e 2.382 s de espera. A política local usa o limite total mais 24 h, incluindo pausas da run. Continua faltando um sinal confiável de retry do cliente. |
| 3. Revisão | A indicação de oscilação inclui os números dos dois itens, começando em 1. Mais verbos opostos e alternativas com caixa e pontuação normalizadas | Testes de múltiplos itens, ordens contrárias e alvos diferentes. A análise ainda é lexical. |
| 4. Recuperação | A retomada distingue o registro do worktree de um worker Kiro já encerrado | O teste reproduziu o relançamento de processo para um worker encerrado. Agora a run volta com o lead, bloqueia a tarefa interrompida e envia um aviso. Essa simulação de pausa e retomada não cobre queda forçada em cada ponto de gravação. |
| 5. Login, pausa e atualização | Login explícito do Claude em diretório temporário, espera pelo checkpoint, métricas por fase, parada segura do daemon ocioso | A troca com daemon real falhou quando o socket fechou mas o processo reteve o executável. Corrigido o encerramento do binário. A retomada após reconstrução das projeções preservou o checkpoint sem relançar um Kiro já encerrado. |

Os comandos novos só passam a valer após instalar uma versão que inclua estas ondas. Os critérios abaixo servem também como roteiro para testes futuros.

## Complemento da quinta onda sobre o Chaves

O perfil do lead gerado para o Claude no macOS permitiu ler um item fictício e impediu sua atualização no chaveiro temporário. Uma tentativa separada de liberar só o arquivo do banco não resolveu a criação nesse experimento. O teste de gravação externa seguido de leitura protegida passou. A política do sandbox não foi ampliada. O launcher e o attach agora recebem o atalho local `Ctrl-] r`. Em ambos, o teste com PTY verificou cancelamento, confirmação, autenticação simulada e envio da próxima mensagem pela conexão original.

## Limites da quinta onda

O login foi exercitado com cliente simulado para sucesso, interrupção e status negativo. A renovação real depende da conta e da interação do usuário. A proteção do Chaves continua valendo. A parada ociosa valida a identidade do executável e recusa outra instalação. Um daemon antigo requer a manutenção manual descrita no [guia de operação](operacao.md). A reconstrução foi testada após parada controlada. A queda abrupta em cada instrução da submissão e a causa dos intervalos históricos no serviço externo continuam sem comprovação.

## Critérios para prevenir repetição

1. **P0 — Entrega e recuperação.** Interromper o daemon antes e depois de gravar a submissão, repetir após reinício e concorrer com submissão explícita. Exigir zero aprovações implícitas, no máximo uma submissão válida, uma notificação recuperável quando couber e nenhuma tarefa em andamento sem dono após reconciliação. Manter a escolha de worker com o humano.
2. **P0 — Intervalos sem explicação.** Rodar o mesmo roteiro e as mesmas barreiras nos dois pares de PTYs, com e sem daemon. Atrasar separadamente hook, leitura da resposta e consumidor de saída. Medir tempo até a próxima decisão, hook até envio e idade da última atividade. Separar o tempo sem classificação. Correlacionar retries só quando o cliente os expuser. Na branch a janela de 256 marcas fica em memória e o motivo de retry é nulo. Coletar antes de reiniciar, sem registrar dados de trabalho.
3. **P1 — Prazos.** Reproduzir os 39 min 42 s de espera em uma rodada de 45 min com resposta humana, espera sobreposta, pausa, retomada e reinício. Conferir o saldo de execução, o acumulado humano e um prazo absoluto definido para a tarefa. Ao vencer, bloquear sem conceder permissão.
4. **P1 — Reconexão e manutenção.** Testar duas janelas simultâneas, troca de lead e ID obsoleto. Mostrar progresso de PAUSING por fase e orientar o comando atual em cada estado. Simular atualização com daemon ocioso, sessão iniciando e runs pausadas. Exigir recusa segura quando houver trabalho vivo e preservação de todos os checkpoints.
5. **P1 — Revisão.** Usar pares sintéticos rotulados por alvo, camada, ação e polaridade. Cobrir sinônimos, negação, múltiplos itens da mesma chave e rodadas intermediárias. Registrar os índices que motivaram a escalada para auditoria sem reproduzir o texto.

## Como verificar

Consultar o [diagnóstico técnico do Kiro](kiro-continuity.md) e o [guia de operação](operacao.md). Para a validação completa, executar `scripts/check-resumido.sh dados`, `scripts/check-resumido.sh local` e `CONTAINER=kiri scripts/check-resumido.sh linux`. Validar também o contrato do CLI com `cargo test -p octryx-adapters --lib validate_native_kiro_agent -- --ignored`. Essa validação verifica o agente gerado e opções do CLI. Ela não exerce uma conversa autenticada com o modelo.

A primeira tentativa Linux esgotou o disco durante a linkedição. O cache de compilação do Octryx ocupava 50 GiB. A remoção apenas dos artefatos de build desse volume restaurou espaço. Conferir espaço livre e uso do cache antes de compilações longas. Preservar volumes de dados e caches de outros projetos.

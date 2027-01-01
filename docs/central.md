# Central de execução

A candidata 0.8 inclui uma janela para macOS e Linux. Veja `apps/desktop/README.md` para instalação e testes. As duas interfaces consultam o mesmo daemon. Uma fila vazia significa que não há intervenção pendente. Use **Pausadas** para revisar checkpoints antigos.

Abra `octryx monitor` em outra aba no computador do daemon ou via SSH. A central usa o socket local e aceita teclado e mouse. Use um terminal de pelo menos 36 colunas e 9 linhas. Com `octryx monitor --bell`, o terminal também emite um sinal quando aparecem novas pendências após a primeira leitura.

| Controle | Função |
| --- | --- |
| 1 · Fila | Aprovações por prazo, sessões que pedem atenção e tarefas bloqueadas, escaladas ou sem worker ativo |
| 2 · Equipe | Projetos, runs ativas, sessões, último sinal disponível e tarefas abertas |
| 3 · Pausadas | Runs por pasta de projeto, da pausa mais recente à mais antiga, com data local e tempo em pausa |
| 4 · Histórico | Runs encerradas conhecidas pelo daemon e últimas 100 decisões confirmadas nesta janela |
| Clique ou Enter | Abrir os detalhes da linha |
| Roda, j / k ou setas | Mover a seleção ou rolar detalhes |
| Esc | Cancelar a confirmação ou fechar os detalhes |
| q ou Ctrl-C | Sair da central e manter as runs |

## Retomar ou encerrar

Na aba **Pausadas**, clique em uma linha ou pressione Enter para ver pasta, identificadores completos, perfil e tarefas abertas. Use **Retomar** (`r`) para reiniciar a equipe com as configurações salvas. Confira a pasta e confirme com `s`. Acompanhe a execução na aba Equipe.

Para encerrar uma execução, abra seus detalhes e escolha **Encerrar** (`e`). Para encerrar várias, marque as caixas com o mouse ou a barra de espaço e escolha **Encerrar selecionadas**. Confira cada identificador, role até o fim e confirme com `s`. Esc cancela. Trocar de aba limpa a seleção.

O encerramento é definitivo. Pode remover checkpoints e worktrees elegíveis. O daemon valida a data da pausa antes de encerrar cada run. Se a execução mudou, se a confirmação falhar ou se o daemon não reconhecer `expected_paused_at`, o lote para. As operações já concluídas permanecem válidas. Atualize o daemon quando estiver ocioso se a versão em uso ainda não aceitar essa proteção.

## Aprovar ou negar

1. Na fila, clique no pedido ou selecione com as setas e pressione Enter. Confira sessão, tarefa, pasta, regra, alvos e comando. Role até o fim para liberar os botões.
2. Clique em **Aprovar** (`a`) ou **Negar** (`n`). Comandos ausentes ou truncados só podem ser negados.
3. Confira a decisão e clique em **Sim** (`s`). A central verifica a sessão e reconsulta o pedido antes de enviar a decisão ao daemon. Se a confirmação falhar, confira a fila ou `octryx approvals` antes de tentar de novo. Não há reenvio automático.

Um hook expirado pode continuar na fila. Dependendo da operação e da política, aprovar depois do prazo pode liberar uma nova tentativa uma única vez por até 30 minutos. A central não repete o comando. A decisão registrada no histórico não comprova a execução.

## Responder no terminal do agente

Clique na sessão na aba Equipe ou em um alerta de sessão na Fila. Selecione **Abrir terminal** (`t`). A central valida a sessão na run ativa e usa `octryx attach`. A partir daí o teclado controla diretamente o agente. Para voltar, use o prefixo configurado (por padrão `Ctrl-]`) seguido de `d`. A atualização da central e os avisos ficam suspensos durante o acesso.

## Consultar sem interagir

Use `octryx monitor --once` para imprimir a fila e a equipe ou `octryx --json monitor` para obter os dados estruturados. Redirecionar a entrada ou saída também produz uma única leitura. Essas consultas omitem comandos, resumos, prompts e conteúdo do terminal.

Na saída de `--once`, as runs pausadas aparecem no fim da lista. A fila e os snapshots mostram tarefas apenas de runs não pausadas.

A central consulta `run.list`, `run.inspect` e `approval.list` em sequência e espera três segundos entre coletas. Uma mudança durante a leitura pode aparecer só na próxima atualização. Se a coleta falhar ou levar mais de 15 segundos, a tela interativa descarta os dados e tenta novamente. Use `--once` para diagnosticar falhas.

## Ideias para próximas entregas

```text
OCTRYX    2 projetos    2 pendências                     [1] Fila   [2] Equipe
  PROJETO    PAPEL      CLIENTE    ESTADO                AÇÃO
> Aurora     worker     Kiro       terminal há 02m       abrir PTY
  Aurora     worker     Agy        aprovação em 42s      revisar pedido
  Farol      lead       Codex      executando            inspecionar
  Farol      revisor    Claude     sem sinal há 05m      ver último evento
```

Uma opção futura é um aplicativo desktop em Rust com janela própria, sala em pixel art, barra de menus e notificações acionáveis. É a melhor opção quando a prioridade é acompanhar a equipe sem manter o terminal à vista. O custo é distribuir e manter outra aplicação, gerenciar foco e integrar o terminal.

As duas opções podem reutilizar um módulo Rust para a projeção de eventos, fila de decisões e reconexão. Antes de construir duas interfaces, avaliar uma com duas runs simultâneas, uma aprovação vencida e uma pergunta nativa no Kiro. Medir o tempo até identificar e abrir a pendência certa, o número de trocas de janela e a preservação da sessão ao voltar.

## O que precisa da minha atenção?

A tela inicial ordena as pendências por prazo e mostra projeto, run, lead, worker, tarefa, último sinal e ação possível. No terminal, cada agente pode ter um personagem desenhado com blocos de texto e um modo compacto para janelas estreitas. Cor, forma e texto identificam estados. Tarefas aprovadas vão para o histórico. O foco é reduzir interrupções e preservar as decisões do operador.

| Evidência | Ação disponível | Limite |
| --- | --- | --- |
| Aprovação do Octryx em aberto | Inspecionar operação, alvo, regra e escopo antes de aprovar ou negar | Reconsultar o ID e a sessão. Bloquear aprovação de comando truncado |
| Hook expirado, decisão ainda pendente | Explicar a autorização para tentativa posterior | Mostrar decisão e consumo separadamente. Nunca repetir o comando pelo usuário |
| Cliente esperando no terminal | Abrir o PTY correto e dar foco ao humano | Sem injetar respostas ou converter em autorização do daemon |
| Falha de login | Mostrar recuperação explícita e retorno ao lead | Nenhum segredo ou login automático |
| Busy sem sinal | Mostrar idade de PTY, hook e decisão, e indicar lacunas | Sem atribuir causa ao provedor ou trocar worker |
| Worker encerrado sem entrega | Exibir branch, checkpoint, última revisão e retomada | Reatribuição precisa de escolha humana |

## Entregas propostas

1. **Histórico local.** Agregar transições por sessão e pedidos por ID. Distinguir pedido, expiração do hook, decisão, consumo e cancelamento. Separar espera de terminal, aprovação e execução. Mostrar intervalos abertos e lacunas após reinício. Medir mediana e p95 por cliente, proporção de rodadas interrompidas e pedidos repetidos pela mesma regra. Não somar intervalos sobrepostos como tempo de parede. Testar com relógio virtual, duas runs e reconexão.
2. **Evolução do monitor.** Seguir eventos com sequência e reconstruir após lacunas. Mostrar o perfil efetivo da sessão com origem por campo, incluindo global, projeto, função, configuração congelada e opção transitória. Diferenciar a configuração atual da usada no lançamento. Se a origem não foi registrada, indicar indisponível. Nunca enviar ambiente, argumentos brutos, prompt, tela ou credenciais para o painel.
3. **Fila humana.** Usar o fluxo existente de aprovações e as permissões humanas do daemon. Renderizar dados não confiáveis como texto, confirmar operação e escopo em tela dedicada e rejeitar pedido obsoleto ou já decidido em outra janela. Validar concorrência com a CLI, sessão encerrada, tentativas de decisão por agente, troca de projeto e expiração. O terminal abre por ID validado, sem executar texto sugerido pelo agente.
4. **Notificações opcionais.** Agrupar avisos por pendência, retirar resolvidos e oferecer “Abrir na central”. Usar [ações nativas do macOS](https://developer.apple.com/documentation/usernotifications/declaring-your-actionable-notification-types) quando houver aplicativo registrado. Manter um modo silencioso e a CLI funcional. Testes usam apenas destinos simulados.

Acompanhar o resultado por versão e perfil. Comparar interrupções por rodada, tempo até atendimento, aprovações não consumidas e retomadas bem-sucedidas. Um ganho de velocidade só é aceitável se as políticas de autorização, confinamento e auditoria continuarem válidas.

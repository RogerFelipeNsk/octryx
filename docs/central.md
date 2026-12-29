# Central de execução

Proposta para depois da 0.7.0. Os comandos e os atalhos da central ainda estão em discussão.

## Terminal ou aplicativo nativo?

A primeira opção é um monitor em Rust no terminal, aberto em outra aba com `octryx monitor`. Ele funcionaria como cliente do socket local, inclusive por SSH na máquina do daemon. A tecla Enter abriria a pendência selecionada. Para uma pergunta do cliente, a central entregaria o terminal ao PTY da sessão. O atalho atual de desconexão, Ctrl-] seguido de d, devolveria o controle à central. Para uma aprovação do Octryx, Enter abriria os detalhes e a decisão exigiria confirmação separada.

```text
OCTRYX    2 projetos    2 pendências                     [1] Fila   [2] Equipe
  PROJETO    PAPEL      CLIENTE    ESTADO                AÇÃO
> Aurora     worker     Kiro       terminal há 02m       abrir PTY
  Aurora     worker     Agy        aprovação em 42s      revisar pedido
  Farol      lead       Codex      executando            inspecionar
  Farol      revisor    Claude     sem sinal há 05m      ver último evento
```

Uma segunda opção é um aplicativo desktop em Rust com janela própria, sala em pixel art, barra de menus e notificações acionáveis. É a melhor opção quando a prioridade é acompanhar a equipe sem manter o terminal à vista. O custo é distribuir e manter outra aplicação, gerenciar foco e integrar o terminal.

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
2. **Monitor somente leitura.** Cliente Rust local conectado pelo socket do usuário. Carregar runs, sessões, tarefas e aprovações, seguir eventos com sequência e reconstruir após lacunas. Mostrar o perfil efetivo da sessão com origem por campo, incluindo global, projeto, função, configuração congelada e opção transitória. Diferenciar a configuração atual da usada no lançamento. Se a origem não foi registrada, indicar indisponível. Nunca enviar ambiente, argumentos brutos, prompt, tela ou credenciais para o painel.
3. **Fila humana.** Usar o fluxo existente de aprovações e as permissões humanas do daemon. Renderizar dados não confiáveis como texto, confirmar operação e escopo em tela dedicada e rejeitar pedido obsoleto ou já decidido em outra janela. Validar concorrência com a CLI, sessão encerrada, tentativas de decisão por agente, troca de projeto e expiração. O terminal abre por ID validado, sem executar texto sugerido pelo agente.
4. **Notificações opcionais.** Agrupar avisos por pendência, retirar resolvidos e oferecer “Abrir na central”. Usar [ações nativas do macOS](https://developer.apple.com/documentation/usernotifications/declaring-your-actionable-notification-types) quando houver aplicativo registrado. Manter um modo silencioso e a CLI funcional. Testes usam apenas destinos simulados.

Acompanhar o resultado por versão e perfil. Comparar interrupções por rodada, tempo até atendimento, aprovações não consumidas e retomadas bem-sucedidas. Um ganho de velocidade só é aceitável se as políticas de autorização, confinamento e auditoria continuarem válidas.

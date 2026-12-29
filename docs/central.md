# Central de execução

[Prévia interativa local](central.html) · Proposta para depois da 0.7.0. Abra o HTML no navegador. Os dados são fictícios e os controles simulam decisões apenas em memória.

## O que precisa da minha atenção?

A tela inicial ordena as pendências por prazo e mostra projeto, run, lead, worker, tarefa, último sinal e ação possível. A sala em pixel art e a lista acessível usam os mesmos dados. Cor, forma e texto identificam estados. Tarefas aprovadas vão para o histórico. O foco é reduzir interrupções e preservar as decisões do operador.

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
2. **Painel somente leitura.** Aplicativo local conectado pelo socket do usuário. Carregar runs, sessões, tarefas e aprovações, seguir eventos com sequência e reconstruir após lacunas. Mostrar o perfil efetivo da sessão com origem por campo, incluindo global, projeto, função, configuração congelada e opção transitória. Diferenciar a configuração atual da usada no lançamento. Se a origem não foi registrada, indicar indisponível. Nunca enviar ambiente, argumentos brutos, prompt, tela ou credenciais para o painel.
3. **Fila humana.** Usar o fluxo existente de aprovações e as permissões humanas do daemon. Renderizar dados não confiáveis como texto, confirmar operação e escopo em tela dedicada e rejeitar pedido obsoleto ou já decidido em outra janela. Validar concorrência com a CLI, sessão encerrada, tentativas de decisão por agente, troca de projeto e expiração. O terminal abre por ID validado, sem executar texto sugerido pelo agente.
4. **Notificações opcionais.** Agrupar avisos por pendência, retirar resolvidos e oferecer “Abrir na central”. Usar [ações nativas do macOS](https://developer.apple.com/documentation/usernotifications/declaring-your-actionable-notification-types) quando houver aplicativo registrado. Manter um modo silencioso e a CLI funcional. Testes usam apenas destinos simulados.

Acompanhar o resultado por versão e perfil. Comparar interrupções por rodada, tempo até atendimento, aprovações não consumidas e retomadas bem-sucedidas. Um ganho de velocidade só é aceitável se as políticas de autorização, confinamento e auditoria continuarem válidas.

# Operação do Octryx

Use este roteiro para atualizar uma instalação, distribuir tarefas e retomar uma execução. A [arquitetura](architecture.md) descreve os componentes internos. O [histórico de versões](../CHANGELOG.md) registra quando cada recurso entrou.

## Experimentar o Desktop 0.8

Use a janela, a CLI e o daemon da mesma candidata. O guia em `apps/desktop/README.md` mostra como separar o diretório de dados da instalação estável. Prefira um clone descartável para testar configurações locais. A janela pode ser fechada durante uma execução. Para conferir o estado fora dela, rode `octryx monitor --once` com o mesmo diretório de dados.

## Atualizar sem interromper sessões

Desde a versão 0.4.0, instalações feitas pelo instalador de releases incluem `update` e `rollback`. Para migrar da 0.3.0, siga as [instruções para instalações antigas](../README.md#older-releases). Para uma compilação local, siga o [guia de compilação](../README.md#install-from-source).

Em um terminal humano, confira os binários e a atualização disponível.

```sh
command -v octryx
octryx --version
octryxd --version
octryx --json update --check
```

Se o daemon estiver ativo, consulte `octryx status`, `octryx sessions` e `octryx runs`. O campo `version` de `status` identifica o processo em memória. Ele pode ser mais antigo que o executável no disco.

1. Pause cada execução que precisa continuar com `octryx pause RUN_ID`. Confira o estado em `octryx runs --all`.
2. Na versão 0.6.0, se o daemon continuar ativo, use `octryx stop --all` **somente quando for seguro encerrar todas as sessões restantes**. Mesmo sem sessões, o daemon segura o bloqueio até encerrar. Se a troca foi adiada, confira o encerramento do processo antes de repetir a operação. Preserve os arquivos de bloqueio.
3. Execute `octryx update` com o mesmo diretório de dados do daemon. Para um diretório personalizado, use `octryx --data-dir "$DIR" update` e mantenha essa opção nos demais comandos.
4. Confira as duas versões no disco e repita `octryx --json update --check`. Com a versão estável mais recente, o campo `available` será `false`. Depois de iniciar o próximo lead, confira `octryx status`.

A atualização requer uma pasta gravável com suporte a links físicos, `curl`, `tar` e GitHub CLI autenticada com `gh attestation verify`. O atualizador verifica o pacote e testa os binários com um daemon temporário. No Linux, inclui o lançador do sandbox. Se a verificação de saúde falhar, tenta restaurar o conjunto anterior.

Para desfazer a troca ou recuperar uma interrupção, pare o daemon nas mesmas condições e use `octryx rollback`. O comando funciona sem rede e restaura os binários. Os dados, as configurações e as credenciais permanecem como estão. Preserve o marcador e o backup ocultos na pasta de instalação.

## Escolher projeto e permissões

Em uma pasta com os repositórios Git `api` e `web`, comece pela descoberta.

```sh
octryx workspace list --json
octryx workspace init
octryx workspace status --json
```

A listagem é somente leitura. A inicialização cria `octryx.workspace.toml` sem iniciar um Git na pasta pai ou sobrescrever um manifesto. Revise as bases e as dependências. Configure as [funções globais](workflows.md#enable-a-workflow) e ative o workflow no projeto antes de iniciar o lead. O exemplo abaixo usa a função `implementacao` do fluxo `entrega`.

```sh
octryx workspace permissions api implementacao --action contract.write --path src/lib.rs --task-path 'src/**' --json
octryx workspace run api codex
```

A simulação permite conferir o acesso antes de alterar o manifesto. Para restringir permissões, revise a proposta e use `--apply` em um terminal humano. Uma negação prevalece sobre as concessões. Cada projeto tem sua própria execução. Mudanças de topologia ou permissões exigem uma nova execução.

Para uma entrega coordenada, confira `pr`, `head` e `target` de cada projeto na ordem de dependências. Depois de uma interrupção, valide os remotos e atualize as referências locais antes de repetir uma operação. O [guia de workspaces](workspaces.md#coordinating-delivery) explica as condições para merge, tag e publicação.

### Vincular clones do mesmo projeto

Quando um repositório versiona `octryx/projeto.toml` (neste repositório, `id = "octryx-450246a6d620"`), a pasta `octryx/` fica protegida contra escrita por workers. Consulte o estado com `octryx projeto status` (não exige terminal humano). Para confirmar o vínculo, use `octryx projeto vincular [--confirmar]` em um terminal humano fora de sessões e do sandbox (`require_human()`).

```sh
octryx projeto status
octryx projeto vincular
octryx projeto vincular --confirmar
```

- **Pasta nunca vinculada sem `octryx/projeto.toml`:** vale o comportamento por pasta.
- **Clones com vínculo confirmado:** compartilham entregas no daemon e o board local (rascunhos, cards e delegação) sem migrar nem apagar dados existentes. No board local, a pasta já vinculada continua no board compartilhado mesmo em uma branch sem `octryx/projeto.toml` (só deixa de participar se passar a declarar outro ID). Se o registro `projects.json` não puder ser lido, a pasta sem estado próprio recebe erro com o motivo sem criar um novo estado, e a pasta com estado próprio continua abrindo o seu com `aviso`. Entregas no daemon continuam dependendo de `octryx/projeto.toml`.
- **Clone sem vínculo confirmado:** permanece isolado e recebe `aviso` orientando rodar `octryx projeto vincular`.
- **Dois clones que já tinham `state.v1`:** cada um continua vendo o seu e recebe `aviso` dizendo que o board não está compartilhado (nenhum estado é apagado, movido ou reescrito). A credencial do board continua sendo de cada pasta.
- **Limites atuais:** o vínculo existe apenas na CLI, ainda não há comando para desfazer um vínculo e ele vale somente nesta máquina.

## Diagnosticar permissões

Desde a versão 0.6.0, execute `octryx doctor permissions` ou `octryx --json doctor permissions` com o daemon correspondente ativo. O relatório conta sinais nas últimas 2.000 posições do log global. Um pedido pode aparecer em mais de uma etapa. Um erro nos checks pode indicar falta de acesso ao Git ou ao sistema de arquivos. Confirme a causa antes de alterar o sandbox.

- Para pedidos do Octryx, abra `octryx approvals` ou use `Ctrl-] a`. O lead recebe o ID do pedido de ferramenta do worker. O prazo padrão passa de 120 para 300 segundos. Ao expirar, o hook recusa a ação e o pedido continua aberto para decisão humana. Em configurações explícitas, inclua `approval.requested` em `[notify] on`. Na 0.5.0, esses ajustes podem ser feitos manualmente para novas execuções.
- Para um menu nativo do Kiro, confira o terminal da sessão. Se a ferramenta recusar escrita fora do escopo, use o worktree ou o caminho absoluto fornecido por `printenv TMPDIR`. O daemon limpa a pasta temporária do worker no encerramento normal. Evite remoção recursiva manual.
- Se o Claude informar que não conseguiu salvar o login no Chaves do macOS, execute `claude doctor` fora do Octryx em uma pasta confiável. O Seatbelt pode bloquear a gravação mesmo com o chaveiro desbloqueado. `claude auth status` confirma o login, mas não testa a gravação. Renove o login fora do sandbox com `claude auth login` e teste uma mensagem no Claude direto antes de repetir no Octryx. Se voltar a falhar apenas no lead protegido, evite repetir `/login` ali. Use outro lead ou continue no Claude direto. O comando `octryx claude --no-sandbox` inicia outro lead sem a proteção do sistema operacional e exige aceitar esse risco. Preserve as proteções do chaveiro e nunca envie credenciais ao agente. Veja o [guia de recuperação do Claude](https://code.claude.com/docs/en/troubleshoot-install) antes de sair da conta, pois o logout também remove segredos de plugins e logins MCP.

## Continuar uma execução

Na pasta do projeto, escolha um dos comandos abaixo.

```sh
octryx continue
octryx continue --with codex --yolo
octryx continue ID_DA_RUN --with agy --dangerously-skip-permissions
octryx runs inspect ID_DA_RUN
octryx doctor runtime
octryx --json doctor --no-harness-exec runtime
```

Ao sair do lead, o Octryx mostra o comando `octryx continue` daquela execução. Reabrir pelo ID de conversa do cliente, como em `octryx agy --conversation=ID` ou `octryx claude --resume ID`, retoma a execução desta pasta que é dona da conversa, em vez de criar outra. Se ela já estiver ativa, o Octryx indica `octryx attach`. Com `--resume` e um ID sem execução correspondente nesta pasta, o Octryx recusa em vez de abrir uma nova. Para ignorar essa conferência, coloque a opção depois de `--`.

Se houver várias runs, escolha pelo número no terminal ou informe o ID antes de `--with`. Sem terminal, o ID é obrigatório nesse caso. Uma run ativa com o mesmo perfil e sem opções abre o lead existente. Durante a pausa ou retomada, o cliente acompanha a transição. Trocar de perfil ou fornecer opções em uma run ativa solicita uma pausa e reinicia a equipe pelo checkpoint. Se o novo cliente falhar, consulte o estado antes de repetir.

As opções após o perfil valem só para a nova inicialização do lead. Os dois exemplos reduzem proteções nativas. O sandbox da run e a política dos workers permanecem como estavam. A troca de cliente recupera o worktree e o briefing. A conversa nativa só pode voltar com o perfil compatível e o identificador disponível.

Use `--json runs inspect ID_DA_RUN` para conferir tempos, tarefas sem worker, revisões e falhas recentes. No Kiro, `terminal_wait` indica atenção no terminal, `approval_wait` indica aprovação pendente naquele instante e `no_signal` indica ausência de sinal. Compare a idade da última saída PTY e do último estágio. A causa de uma espera no provedor pode continuar desconhecida.

O diagnóstico consulta versões e o estado do login Claude. A opção `--no-harness-exec` evita executar os clientes. O resultado nulo indica dado indisponível. Um login válido fora do sandbox não comprova que uma renovação dentro dele terá acesso ao Chaves.

## Reconexão e atualização

A partir da 0.7.0, use `octryx attach --run ID_DA_RUN` para resolver o lead vivo de uma execução ativa. O comando falha se o lead já saiu. Não cria outra sessão. Em `PAUSING`, aguarde o checkpoint. Em `RESUMING`, aguarde `ACTIVE`. Somente `PAUSED` admite `--resume`. A conexão pelo ID de sessão continua disponível.

Antes da troca de versão, consulte `octryx --json update --check`. A chave `daemon_lock` indica o bloqueio no diretório de dados e `binary_lock` indica o bloqueio do executável, inclusive por daemon com outro diretório de dados. Um valor nulo significa que a sondagem não foi conclusiva. Um valor falso vale apenas naquele instante. O instalador sempre adquire os locks exclusivos antes da troca. Não apague os arquivos de lock.

Quando o CLI e o daemon já incluem a operação `system.stop_idle`, a troca solicita o encerramento do daemon ocioso dessa instalação no diretório de dados selecionado. A solicitação exige um chamador humano e é recusada durante outras chamadas em processamento, runs ativas ou em transição, sessões vivas, revisões, checks ou aprovações pendentes. O daemon fecha a admissão de novas chamadas antes de liberar os locks. Se outro daemon usar o mesmo executável, a troca continua bloqueada. A atualização não envia sinais a processos e não chama a parada global.

A partir do atualizador 0.7.0, a preparação do pacote antecede a parada ociosa. Após a troca, o próximo lançamento verifica a versão do daemon, os perfis e as referências Git de checkpoints pausados. Uma pendência gera aviso e nova tentativa no lançamento seguinte. A atualização feita pelo binário antigo segue as regras daquela versão.

### Recuperar o Claude após falha no Chaves

Com o novo CLI, se o Claude ainda estiver aberto, use **Ctrl-]** seguido de **r** no launcher ou no `octryx attach`. Se configurou outro prefixo, use-o no lugar de Ctrl-]. Digite `renovar` e Enter para confirmar, ou apenas Enter para cancelar. O terminal local executa `claude auth login` em uma pasta temporária e verifica `claude auth status --json`. As respostas de autenticação ficam no terminal humano. A conexão com o PTY permanece aberta. Quando o login for confirmado, reenvie a mensagem. Não há reenvio automático de comandos. Se o cliente já tiver saído, aguarde a pausa e siga o procedimento abaixo.

**Limite verificado no macOS.** Um teste com o perfil Seatbelt de lead Claude, HOME fictício e chaveiro descartável leu o item sintético, recebeu `Operation not permitted` na atualização e leu o novo valor depois da gravação externa. Isso comprova a restrição no teste. O aviso do cliente sozinho não identifica a causa de todas as ocorrências. A política permanece inalterada. Autorizar gravação na pasta de chaveiros compartilhada alcançaria outros itens e processos. A renovação assistida continua exigindo o operador.

Para repetir em um Mac autenticado, em um checkout fora de diretórios temporários liberados, execute `cargo test -p octryx-adapters --lib claude_lead_keychain_read_and_refresh_are_distinct -- --ignored`. O teste cria e apaga o próprio chaveiro, sem consultar as credenciais do Claude.

Em um terminal humano, na pasta do projeto, consulte `octryx runs --all`. Com a run ativa e o lead acessível, use `octryx attach --run ID_DA_RUN`. Se uma sessão aberta precisar apenas de login, execute `claude auth login` em outro terminal e tente novamente na sessão protegida. Para renovar e retomar uma run já em pausa, use uma única vez o comando abaixo com o novo CLI.

```sh
octryx claude --renew-login --resume ID_DA_RUN
```

A retomada com ID aguarda a conclusão de `PAUSING` por até 180 segundos, informa o tempo de espera a cada 15 segundos e aceita interrupção com Ctrl-C. A espera é do cliente. Interrompê-la não cancela a pausa do daemon. Se a run mudar para `ACTIVE` ou `RESUMING`, o comando orienta a conexão existente. Sem ID, `--resume` continua escolhendo a run já pausada mais recente da pasta.

A opção explícita `--renew-login` executa apenas `claude auth login` e `claude auth status --json` em diretório temporário fora do projeto. O usuário conclui o login diretamente no Claude. O Octryx verifica o campo `loggedIn` e não imprime a resposta de autenticação. Se falhar, a retomada não é enviada. Use o Claude do seu PATH habitual. A opção rejeita `--no-sandbox`, argumentos adicionais e chamadas com token de sessão do Octryx. A proteção do lead continua ativa. O status confirmado não garante que o Chaves aceitará a próxima renovação dentro do sandbox.

O evento `runs.<run>.pause_timing` registra as durações monotônicas em milissegundos da preparação, espera por handoffs e revisões, encerramento e criação dos checkpoints. Também informa quantos handoffs e revisões foram aguardados e se o período de tolerância venceu. É emitido no fim da preparação do manifesto. Não contém o texto dos handoffs.

## Continuidade do Kiro em desenvolvimento

Uma pausa entre decisões de ferramentas pode incluir trabalho real. Enquanto há um turno em andamento, o silêncio e o redesenho de um prompt antigo não bastam para marcar o worker como ocioso. Após 120 segundos em `busy` sem saída do PTY ou hook, o lead recebe um aviso por período de silêncio, salvo se houver aprovação aberta no Octryx. O aviso não concede acesso nem transfere a tarefa.

Quando o Kiro exibe o menu de permissão ou sinaliza a espera por OSC 7501, o lead recebe o saldo da rodada e o comando para anexar o terminal. Somente o humano responde. O runtime desconta essa espera dos relógios de execução e limita a espera humana acumulada a 24 horas por sessão. A expiração bloqueia a tarefa sem conceder permissão. Fechar o menu não comprova que o usuário autorizou a operação.

O watchdog verifica também um prazo absoluto enquanto a tarefa Kiro está em andamento. Ele soma 24 horas ao menor limite total configurado em minutos na tarefa e nas regras do projeto. A contagem começa no início da tarefa ou na última retomada humana da tarefa. Pausas da run contam nesse teto, mesmo quando descontadas do tempo de execução. Uma run que atravessar o teto pausada pode ter a tarefa bloqueada ao retomar. Reiniciar uma sessão não renova o prazo. A verificação também ocorre ao processar progresso e submissão.

Ao sair normalmente, o worker passa pela verificação de commits pendentes. O fluxo de submissão mantém os checks e a revisão. Se faltar uma entrega ou houver feedback para um worker encerrado, o lead recebe a branch e a orientação de recuperação. Confira a branch, o worktree e o feedback. Para autorizar a retomada, execute `octryx task resume ID_DA_TASK`. Reatribua somente com autorização. Reaproveitar arquivos não recupera por si só a conversa nativa.

Ao retomar uma run, o manifesto pode incluir um Kiro que já havia saído com tarefa em andamento ou bloqueada. O Octryx preserva o worktree sem iniciar outro processo para essa tarefa. Quando a projeção confirma o dono encerrado e a tarefa continua em andamento, o runtime tenta bloqueá-la e avisar o lead atual. Se a branch não puder ser lida, o aviso informa essa lacuna.

Cada alerta de silêncio ao lead também tenta registrar um evento `kiro_silence`. O resumo guarda tempo decorrido, idade da saída do PTY, última etapa registrada, idade da etapa e motivo de retry quando conhecido. Não há sinal confiável de retry no CLI atual. Confira o resumo antes de atribuir atraso ao provedor.

Para inspecionar as últimas 256 marcas de uma sessão Kiro, use o filtro abaixo. A janela é volátil e fica no daemon que acompanhou a sessão.

```sh
octryx --json sessions metrics ID_DA_SESSAO | jq '.timing'
```

Cada marca contém milissegundos desde a criação da sessão no relógio monotônico, um número local da chamada e a etapa. O número zero indica um sinal fora da chamada. Compare `hook_enter`, `supervisor_reply`, a decisão, `hook_exit`, `rpc_ready` e `response_sent` na mesma chamada. O envio confirma a escrita no socket. O cliente pode ainda não ter consumido a resposta. `pre_tool` e `post_tool` delimitam callbacks quando disponíveis. Não associe automaticamente ferramentas paralelas. `last_pty_ms` marca a última leitura do PTY. `events_wait` indica espera explícita. `retry_reason` nulo significa que o cliente não informou o motivo. A janela não contém argumentos, prompts, tela, resultados ou identificadores nativos.

Veja a [investigação com PTYs simulados](kiro-continuity.md).

## Distribuir trabalho e acompanhar consumo

O [exemplo de roteamento](routing.example.toml) complementa o [exemplo de workflow](workflows.example.toml). O lead delega por função. O daemon considera os perfis permitidos, a disponibilidade do executável, o orçamento e a separação entre autor e revisor. Use `octryx sessions show SESSION_ID` para conferir o perfil escolhido.

Se o worker saiu e a tarefa continua em andamento, delegue novamente a mesma tarefa e função. O substituto recebe um token novo e reutiliza a worktree, a base e o contrato. Confira o trabalho existente antes de gerar outro commit. Consulte os [critérios de seleção](workflows.md#choosing-workers).

Para importar contadores cumulativos de uma sessão compatível, substitua o arquivo e o identificador pelos da mesma sessão.

```sh
octryx consumo onda --sessao lead.jsonl --exportar | octryx sessions usage SESSION_ID
octryx sessions metrics SESSION_ID
```

Repita a importação antes de delegar para atualizar a medição. A entrada inclui o cache. O orçamento soma a entrada sem cache e a saída. Créditos são informados em milésimos e ficam separados dessa soma. Contadores cumulativos regressivos são rejeitados. Registre lacunas com `--sem-telemetria ROLE CLIENT` no relatório de consumo.

| Saldo efetivo | Efeito sobre novas delegações |
| --- | --- |
| Acima de 30% | Vale a concorrência configurada para perfis gerenciados |
| Acima de 20% até 30% | No máximo um worker simultâneo |
| Acima de 10% até 20% | Bloqueia novos workers e pede preparação para retomar |
| Até 10% | Bloqueia novos workers e pede consolidação do contexto |

O daemon considera o menor saldo aplicável entre execução, perfil e conta do cliente. Sem medição compatível, um perfil com roteamento ativo fica limitado a um worker por vez. Uma faixa mais baixa pode impor limites adicionais. Os limites preservam o trabalho em andamento. Consulte os [exemplos de orçamento](../README.md#usage-and-budgets).

## Retomar uma execução

Se a execução estiver `ACTIVE`, use `octryx runs --json` para localizar o `lead_session_id` atual e `octryx attach ID_DA_SESSAO` para reconectar. Esse ID pode mudar a cada retomada. Para trocar de lead, execute `octryx pause ID_DA_RUN`, aguarde `PAUSED` e então use `octryx codex --resume ID_DA_RUN`. A troca de cliente usa o briefing e não transfere a conversa nativa.

1. Na pausa, o agente grava `.octryx/handoff.md` e chama `handoff_done` com esse caminho. Guarde decisões, trabalho pendente e testes. Exclua credenciais e transcrições.
2. No diretório do projeto, consulte `octryx runs --all` e execute `octryx codex --resume RUN_ID`, substituindo o perfil e o identificador conforme necessário. Após uma queda, procure a execução pausada com motivo `daemon_crash`.
3. O lead consulta a ferramenta MCP `status(summary=true, offset=0)`. Siga `next_offset` enquanto houver outra página. Confira tarefa, rodada, commit, resultado e contagem de checks, bloqueios e `next_action`. Se `incomplete_history` estiver ativo, peça validação humana antes de repetir ações.
4. Leia a caixa de entrada e confira as ações já concluídas. Reautorize o acesso ao GitHub nas novas sessões que precisarem dele. Verifique os remotos antes de reenviar operações.

O daemon registra a retomada e transfere as mensagens pendentes na mesma transação. Quando a preparação falha antes dessa confirmação, corrija o problema indicado e retome a execução pausada. Se o cliente não puder recuperar a conversa nativa, consulte `.octryx/resume-briefing.md`. O resumo funciona independentemente da compactação nativa, indisponível nos adaptadores atuais.

| Situação | Como agir |
| --- | --- |
| Uma pergunta continua pendente após retomar | Quem perguntou usa `wait_for_events` com o `correlation_id` original de `ask`. Quem recebeu usa o ID da nova entrega em `reply` e `ack`. |
| A confirmação se perdeu | Verifique se a ação já ocorreu antes de processar a reentrega. Confirme a mensagem com `ack`. |
| Três esperas consecutivas retornaram vazias | Ao receber `intervention`, interrompa as consultas e peça ajuda se houver bloqueio. O recebimento de mensagens reinicia a contagem. |
| A revisão foi escalada com `stale_checks` | Confira `octryx task show TASK_ID`, a árvore de trabalho e a base. Solicite nova validação humana. Históricos antigos podem não ter evidência suficiente para reaproveitar os checks. |

## Encerrar e limpar

Use `octryx end RUN_ID` quando o trabalho terminar. O encerramento avalia a remoção das worktrees da execução. A limpeza automática exige entrega aprovada, worker original encerrado e commit já integrado à base principal. Arquivos locais, inclusive artefatos ignorados, podem impedir a remoção.

Antes de uma limpeza manual, atualize as referências Git do projeto e consulte `octryx clean`, `octryx clean --dry-run` ou `octryx clean --json`. Sem `--apply`, `--dry-run` é o padrão e nada é removido; informar `--dry-run` e `--apply` juntos é recusado. A resposta de `clean.list` e a seção somente leitura **Uso de disco e limpeza simulada** em Configurações no Desktop mostram o uso de disco de `<data_dir>` por categoria (`worktrees`, `sessions`, `database`, `boards`, `runs`, `sandbox`, `other`) e o espaço liberável simulado, preservando todo trabalho não integrado. Revise os motivos de retenção e execute `octryx clean --apply` para confirmar a remoção dos itens elegíveis. Um squash pode impedir a comprovação de ancestralidade. Consulte as [regras de limpeza](../README.md#cleaning-old-worktrees).

O log bruto de terminal (`pty.raw.log`) fica desligado por padrão. Para diagnóstico, habilite-o apenas na configuração global (`[daemon] raw_pty_log = true`) ou com `OCTRYX_RAW_PTY_LOG`. O `octryx.toml` do projeto não pode habilitá-lo. Logs brutos gravados antes dessa mudança permanecem no disco.

## Interrupções e notificações

Consulte `octryx approvals` ou use Ctrl-] seguido de a para pedidos do daemon. Se a lista estiver vazia e uma sessão estiver em `needs_attention`, consulte `octryx sessions` e abra `octryx attach ID_DA_SESSÃO`. O cliente pode exigir uma resposta no próprio terminal. A expiração da espera do hook permite que o pedido continue pendente. Uma autorização posterior pode ser consumida na tentativa seguinte.

Para receber apenas alertas que podem exigir intervenção, ajuste a seção existente no TOML do projeto antes de iniciar a equipe.

```toml
[notify]
on = ["needs_attention", "approval.requested", "blocked", "escalated", "hook_failure", "reviewer_unavailable"]
```

Veja também a [central de execução](central.md).

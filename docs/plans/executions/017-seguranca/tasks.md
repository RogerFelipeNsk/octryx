# EXEC-017 — Tarefas

## TASK-T1 — Loop do agendador

**Causa.** `DbCommand::ProcessExpired` (`crates/octryx-bus/src/sqlite.rs`) sinaliza `pending_watch_tx` sempre que existe entrega vencida reentregável. O agendador (`run_accept_and_scheduler_loop` em `crates/octryxd/src/daemon.rs`) vê a versão mudar, pula a espera de 250 ms e repete, sem parar, enquanto ninguém buscar a entrega.

**Primeiro o teste que falha** (`crates/octryxd/tests/daemon_tests.rs`): bus que delega a um `SqliteBus` real e conta as chamadas a `process_expired` e `next_pending_deadline`; uma entrega vencida com `max_deliver` alto e nenhum consumidor. Em 1 s, o número de chamadas é pequeno e não cresce numa segunda janela de 1 s. Mostre que falha no código atual.

**Correção.** Cada vencimento acorda os consumidores uma vez. O laço de escrita do bus guarda em memória a marca do último instante processado:

- `next_pending_deadline` devolve o menor prazo **posterior à marca** (sem marca, o menor de todos).
- `process_expired` processa como hoje os que estouraram `max_deliver`, mas só sinaliza os canais se houve advisory ou entrega com prazo posterior à marca; depois avança a marca para `now`.
- Qualquer escrita que grave um prazo menor ou igual à marca (`nak` com atraso zero, relógio que andou para trás, `fetch`) recua a marca para antes desse prazo, para que ele não se perca.
- Marca vazia ao abrir o banco: entregas antigas acordam os consumidores uma vez após o reinício.
- O agendador perde a espera fixa de 250 ms. Atualize a documentação do trait `EventBus`.

**Testes obrigatórios:** o do laço acima; no bus, vencimento sinaliza uma vez só; prazo que vence entre duas consultas não se perde; `nak` com atraso zero depois da marca gera novo sinal e, em `max_deliver`, o advisory; relógio que recua não perde prazo; entrega vencida continua disponível para `fetch`; reabrir o banco sinaliza de novo uma vez. `consumer_tests.rs` e `daemon_tests.rs` seguem passando.

## TASK-T2 — Entregas de sessões encerradas

- Novo método no trait `EventBus` para remover consumidores por nome, numa transação: apaga de `consumers`, `pending` e `inbox_deferred`, e sinaliza a mudança de pendências. Nome inexistente não é erro. O log `events` fica intacto.
- `end_run_inner` (`crates/octryxd/src/runs.rs`): remover os consumidores de inbox de **todas** as sessões da run, inclusive as substituídas em retomadas, depois que as sessões morreram. O lead com kill adiado (`defer_kill_session`) só perde o consumidor depois do kill. Falha na remoção é registrada e não impede o encerramento.
- Ao iniciar o daemon, depois de `reconcile_crashed_runs` e `reconcile_crashed_sessions`, remover os consumidores das sessões de runs `ENDED`.
- Run pausada não perde nada: a retomada lê o inbox da sessão antiga (`redeliver_pending_inbox`).
- Chamadas tardias de uma sessão encerrada (hook, `inbox`) não podem derrubar nada nem recriar o consumidor.

**Testes obrigatórios:** no bus, remover apaga só os consumidores pedidos e mantém os eventos; no daemon, encerrar run ativa com mensagem pendente, encerrar run pausada com mensagem pendente, encerrar pelo próprio lead via token, pausar e retomar com mensagem pendente (reentregue), reiniciar com restos de run encerrada (limpos) e de run pausada (mantidos).

## TASK-T3 — Dependências

- `serde_json` 1.0.157 ou mais; `rusqlite` numa versão com `libsqlite3-sys` 0.39 ou mais; `serde`, `serde_core`, `serde_derive` e `pin-project-lite` em versões não retiradas do crates.io. Mínimos no `Cargo.toml` quando houver correção de segurança. Nada além disso é atualizado sem necessidade.
- `chrono` fica: o aviso RUSTSEC-2026-0543 é de falta de manutenção, não de falha. A exceção e o motivo ficam registrados.
- **Antes de atualizar:** gerar com o código atual um banco pequeno só com dados fictícios e guardá-lo como fixture (`crates/octryx-bus/tests/fixtures/`), com eventos, consumidor, pendência, adiado, task e sessão.

**Teste obrigatório:** uma cópia da fixture abre com o código novo e tudo é lido sem perda; escrever nela funciona.

**Pronto quando:** `cargo audit` sem vulnerabilidades.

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

## TASK-T5 — Auditoria no CI

- `deny.toml` na raiz: licenças aceitas (só as que o grafo atual usa), fontes só do crates.io, `yanked = "deny"`, exceção do RUSTSEC-2026-0543 (`chrono`) com o motivo. Avisos de versão duplicada não derrubam.
- `.github/workflows/audit.yml`: `cargo audit` e `cargo deny check` em pull request, em push na `main`, uma vez por semana e à mão. Permissão só de leitura. Ferramentas em versão fixa.
- `.github/dependabot.yml`: ecossistemas `cargo` e `github-actions`, semanal, com atualizações menores agrupadas.
- Os nomes dos jobs de `ci.yml` não mudam: a proteção da `main` depende deles.

**Pronto quando:** `cargo audit` e `cargo deny check` passam localmente.

## TASK-T6 — Cadeia de release

- Toda action de todos os workflows fixada pelo SHA do commit, com a versão em comentário. SHAs conferidos pelo lead; o worker não inventa nenhum.
- `release.yml`: atestado de origem dos pacotes no job `publish`, antes de criar o release, com `id-token: write` e `attestations: write` só nesse job.
- `SECURITY.md`: versões com suporte, relato pelo canal privado do GitHub (aba Security, "Report a vulnerability"), sem e-mail, e o que o sandbox não cobre, com link para o README.
- `CHANGELOG.md` no formato Keep a Changelog: seção não lançada com o que a EXEC-017 mudou para quem usa, e a 0.1.0.
- `docs/releasing.md`: a `main` só recebe PR, então o commit de release também vai por PR (passos 1 a 3); `CHANGELOG.md` entra no passo a passo; novo passo com `gh attestation verify`.

**Pronto quando:** o YAML é válido e nenhuma action usa tag. O ensaio do release roda depois do push.

## TASK-T8 — Leituras negadas

- Padrão de `[policy] sandbox_deny_read` e `default_deny_read` ganham `~/.config/gh`, `~/.kube`, `~/.docker/config.json`, `~/.npmrc`, `~/.git-credentials` e `~/.cargo/credentials.toml`. Um teste garante que as duas listas não divergem.
- **Credenciais de outros harnesses.** Cada adapter declara as próprias num método do trait `Adapter` (caminhos relativos ao `HOME`):
  - claude: `.claude/.credentials.json`, `.claude.json`, `.claude/backups`
  - codex: `.codex/auth.json`
  - antigravity: `.gemini/oauth_creds.json`, `.gemini/antigravity-cli/antigravity-oauth-token`
  - kiro: `.kiro/secrets.json`, `Library/Application Support/kiro-cli/data.sqlite3`, `.local/share/kiro-cli/data.sqlite3` (e os `-wal` e `-shm`)
  - sem adapter próprio (cursor e grok): `.config/cursor/auth.json`, `.grok/auth.json`
- Worker e revisor oneshot: negadas todas, menos as do próprio adapter e as que ficam sob `sandbox_writable` do perfil em uso. Checks: negadas todas. Vale também quando o usuário define `sandbox_deny_read`.
- **Liberação:** `[policy] sandbox_allow_read` (lista, padrão vazio) tira da negação o caminho exato, depois de expandir `~`, tanto do padrão quanto das credenciais de harness. Ex.: `sandbox_allow_read = ["~/.npmrc"]`. Aparece no template do `octryx init`.
- Seatbelt e Landlock usam a mesma lista final, calculada num lugar só (worker, revisor e checks).
- README: tabela de opções, lista negada, como liberar para registro privado de npm ou cargo e para `gh`, e o limite: o Keychain do macOS não é coberto.

**Testes obrigatórios:** lista final para cada adapter (nega as dos outros, nunca as próprias), para o perfil genérico com `sandbox_writable`, para checks e com `sandbox_allow_read`; no macOS, execução real sob `sandbox-exec` com `HOME` temporário, lendo arquivos fictícios (negados falham, próprios e liberados abrem, arquivo vizinho não negado abre); no Linux, o equivalente em `landlock_tests.rs`; no daemon, um worker falso e um check falso que tentam ler.

## TASK-T9 — Rede dos checks

- `[policy] checks_network`: `allow` (padrão, sem mudança) ou `deny`. Vale só para os checks da task, nunca para worker nem revisor.
- macOS: `(deny network*)` no perfil dos checks. Bloqueio total, inclusive loopback e socket Unix.
- Linux: Landlock cobre só TCP (bind e connect) e exige ABI 4 (kernel 6.7). UDP e socket Unix seguem livres. As regras serializadas ganham um campo com padrão que mantém regras antigas válidas; `octryx-sandbox` aplica.
- **Pedido explícito não falha em silêncio:** com `deny` e sem como aplicar (sandbox desligado, indisponível ou kernel sem ABI 4), o check não roda e o motivo diz o que falta.
- Template do `octryx init`, README e limites documentados. A rede do worker não muda: o lead mede e propõe no relatório.

**Testes obrigatórios:** leitura da opção (padrão, valores, inválido); perfil com e sem a regra, e nunca em worker nem revisor; no macOS, conexão TCP real a um listener local do teste, permitida com `allow` e negada com `deny`; no Linux, o equivalente; `deny` com `worker_sandbox = "none"` recusa o check com mensagem clara.

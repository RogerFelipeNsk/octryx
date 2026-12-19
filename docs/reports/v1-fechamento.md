# Fechamento da v1 — Segurança, Aprovações, Guarda de Git e Atalhos (EXEC-009)

> Última execução da v1 do Octryx. Fecha o modelo de segurança da Control API, a fila de aprovação humana para comandos `ask`, a guarda de refs Git nos worktrees gerenciados, os atalhos `Ctrl-] a/e/t`, as pendências da EXEC-008 e o `README.md` de uso real da v1.

## O que foi construído

| Frente | Entrega |
| --- | --- |
| Identificação do chamador e classes de método (D30 / L1–L2) | Em cada conexão ao Unix socket da Control API, o daemon (`crates/octryxd/src/security.rs`) lê UID e PID do peer (`LocalPeerPid` no macOS, `PeerCredentials` no Linux), recusa UID diferente do daemon e verifica se o processo está dentro da árvore de alguma sessão viva via `getsid(pid)` e cadeia de `ppid` até 64 níveis (`ps -o ppid= -p` com timeout). Todos os métodos são classificados em `MethodClass` (`Public`, `Agent`, `HumanRead`, `HumanAction`) com teste exaustivo em `crates/octryxd/src/rpc.rs`. Chamadas `HumanAction` originadas dentro de uma sessão recebem `ERR_FORBIDDEN` (`-32014`) e registram `security.<sessão>.forbidden`. `run.end` passou a aceitar `RunEndParams` (`run_id` para humano, `token` do lead para a tool `end_run`). |
| Fila de aprovação humana (L3) | Quando `[policy]` avalia um comando `PreToolUse` como `ask`, `hook.report` abre um `ApprovalRequest` (`approvals.<id>.requested` + notificação quando `[notify] on` inclui `approval.requested`) e segura a resposta do hook até `approval.decide` ou expiração em `policy.approval_timeout_seconds` (`crates/octryxd/src/approvals.rs`). Aprovado retorna `allow`; negado retorna `deny` com a nota do humano; timeout retorna `deny` (`approvals.<id>.expired`). Pausa, fim da run, fim/kill da sessão, `system.stop_all` e shutdown negam pedidos pendentes. |
| Guarda de git (L4) | Workers em worktree gerenciado recebem `OCTRYX_ALLOWED_REF=refs/heads/octryx/<sessão>` (preservada também na retomada pela ref atual do worktree). O daemon instala o hook `reference-transaction` (`crates/octryxd/src/cycle.rs`) com marcador, encadeamento preservando `stdin`, escrita atômica e remoção quando o último worker gerenciado do repositório encerra. Sem a variável, o hook não faz nada (humano e checkpoints do daemon não são afetados); com ela, recusa na fase `prepared` qualquer `refs/*` diferente da permitida (pseudo-refs fora de `refs/`, como `HEAD` e `ORIG_HEAD`, passam). |
| CLI, MCP e atalhos `Ctrl-]` | CLI ganhou `octryx approvals`, `octryx approve <id> [--note]` e `octryx deny <id> [--note]` (`crates/octryx-cli/src/main.rs`). Launcher (`crates/octryx-cli/src/{prefix,launcher,attach}.rs`) implementa `Ctrl-] a` (aprovação mais antiga com `y`/`n`), `Ctrl-] e` (últimos 30 eventos; qualquer tecla volta) e `Ctrl-] t` (lista sessões, anexa por número e volta ao lead com `Ctrl-] t`). MCP `end_run` chama `run.end` só com `token`. Hooks `PreToolUse`/`PreInvocation` nos adapters Claude e `agy` configuram timeout `approval_timeout_seconds + 15`. |
| Pendências da EXEC-008 | O evento `runs.<run>.paused` e `CheckpointManifest.paused_at` passam a registrar o horário do fim da pausa (`crates/octryxd/src/runs.rs`), após handoffs, cancelamento de checks/revisões, kill das sessões e snapshots. Corrigida a intermitência sob carga de `guardrails_round_timeout_and_total_time_with_injectable_clock_and_timer` (`crates/octryxd/tests/guardrails_and_stop_tests.rs`) aguardando `Idle` e o eco do prompt inicial antes de avançar o `ManualClock`. |
| Documentação e E2E | `README.md` reescrito em inglês com os comandos reais conferidos no `--help` do binário. Teste ponta a ponta determinístico em `crates/octryx-cli/tests/e2e_exec009.rs` exercita o binário real `octryx` + `octryxd` com harnesses falsos. |

## Modelo de segurança da v1 e seus limites

O Octryx v1 é um runtime **local, de usuário único no SO**. Ele coordena harnesses de IA que rodam sob o mesmo UID do usuário que subiu o daemon.

### O que a v1 garante

1. **Separação entre ações humanas e sessões de agente (D30)**: processos dentro da árvore de uma sessão viva (inclusive após `setsid`) não executam métodos `HumanAction` pela Control API (`task.create`/`assign`/`cancel`, `session.spawn`/`kill`/`attach`, `run.pause`/`run.end` por `run_id`, `run.resume`, `system.stop_all`, `approval.decide`). Toda tentativa negada gera auditoria `security.<sessão>.forbidden`.
2. **Autorização por token e papel no MCP**: o servidor MCP (`octryx mcp`) autentica com `OCTRYX_SESSION_TOKEN` e o daemon aplica o catálogo de tools por papel (`Lead` vs `Worker` vs `Reviewer`).
3. **Core determinístico como dono das transições**: agentes não alteram estado de task diretamente e não aprovam trabalho. Mensagens e payloads vindos de agentes são marcados como dado não confiável; o revisor oneshot roda com ferramentas somente de leitura ancorado no contrato e no diff.
4. **Política de comandos em camadas e fila de aprovação (D26)**: listas de negação estáticas por sessão nos adapters, hook de pré-execução (`deny` / `ask` / `allow`) e aprovação humana explícita para `ask`, com timeout conservador que expira em negação.
5. **Isolamento por worktree e guarda de refs Git (D29, L4)**: cada worker trabalha em um worktree próprio e uma branch `octryx/<sessão>`, com `reference-transaction` impedindo atualizações em `refs/*` alheias enquanto `OCTRYX_ALLOWED_REF` estiver ativa. O merge para a linha principal continua sendo passo manual do humano após `approved`.
6. **Higiene de credenciais e processos**: filtragem `env_allow` por perfil, varredura determinística de segredos e dados pessoais (D19) antes do review, grupos de processo próprios e kill switch `octryx stop --all`.

### Limites explícitos do modelo

- **Mesmo usuário do SO**: qualquer processo rodando com o mesmo UID **fora** da árvore de processos de uma sessão viva continua podendo chamar a Control API como humano. Além disso, se um processo dentro de uma sessão fizer `setsid` **e** se desassociar do ancestral vivo (ex.: *double-fork* com saída do processo pai antes da chamada), ele passa a ser filho do PID 1 com novo `sid` e deixa de ser rastreado pela cadeia `ppid`/`getsid`.
- **Não é sandbox de SO nem container**: não impõe isolamento de rede, filesystem arbitrário fora dos hooks/sandbox do próprio harness, nem limites de CPU/memória ou gasto de API em nuvem além dos guardrails de tempo e rodadas.
- **Permissões prévias no harness**: se o humano já tiver configurado auto-aprovação irrestrita ou bypass de hooks no próprio harness fora do perfil do Octryx, o harness pode executar comandos sem passar pelo hook.
- **Guarda de git baseada em variável de ambiente**: o hook `reference-transaction` confia em `OCTRYX_ALLOWED_REF` no ambiente do processo filho. Se um agente tiver permissão para executar um shell limpando a variável (`env -u OCTRYX_ALLOWED_REF git ...`), o hook interpreta a chamada como humana — por isso a combinação com o sandbox do harness e as regras `deny`/`ask` da política continua necessária.
- **Plataforma e merge**: sem suporte a Windows/ConPTY na v1; sem merge automático das branches dos workers.

## Como usar aprovações e atalhos

### Fila de aprovação via CLI

Quando um worker tenta executar um comando que casa com `[policy] ask_patterns` no `octryx.toml` (por exemplo `rm -r …` ou `git branch -D …`), a chamada de hook fica aguardando decisão até `approval_timeout_seconds` (padrão `120` s; configurável em `[policy]`).

```bash
octryx approvals
octryx approve apr-1234 --note "limpeza permitida"
octryx deny apr-1234 --note "mantenha a branch da task"
```

Para receber notificação do sistema operacional quando surgir um pedido, inclua `"approval.requested"` em `[notify] on` no `octryx.toml`.

### Atalhos no launcher (`Ctrl-]`)

Quando você inicia o lead pelo launcher (`octryx claude`, `octryx codex`, `octryx agy`, etc.), o prefixo padrão `Ctrl-]` (configurável em `[ui] prefix_key`) abre overlays determinísticos sem enviar as teclas ao harness:

| Atalho | Ação |
| --- | --- |
| `Ctrl-] a` | Mostra o pedido de aprovação pendente mais antigo e lê `y` (aprova) ou `n` (nega); qualquer outra tecla cancela o overlay. |
| `Ctrl-] e` | Mostra os últimos 30 eventos da run em formato legível; qualquer tecla volta ao terminal do lead. |
| `Ctrl-] t` | Lista as sessões da run, conecta (`attach`) na sessão escolhida pelo número e volta ao lead ao pressionar `Ctrl-] t` novamente. |
| `Ctrl-] 0` / `1..9` / `l` | Volta ao lead (`0`), observa worker `N` (`1..9`) ou abre lista de sessões (`l`). |
| `Ctrl-] p` / `d` | Pausa a run (`p`) ou desconecta do launcher sem encerrar as sessões (`d`). |
| `Ctrl-] Ctrl-]` | Envia um `Ctrl-]` literal para o harness. |

## Critérios de saída da EXEC-009

| # | Critério | Evidência |
| --- | --- | --- |
| X1 | Processo dentro de sessão não executa ações humanas pela Control API (com auditoria) | Validado em caixa-preta pelo lead (`TASK-A1` aprovada) e no E2E determinístico (`e2e_exec009`). |
| X2 | Comando `ask` espera decisão humana (`approve`/`deny`) e expira em negação | Validado em execução real pelo lead com Claude (`TASK-A2` aprovada), em `approval_queue_tests` e em `e2e_exec009`. |
| X3 | Worker não atualiza refs fora da própria branch; humano e checkpoint preservados | `git_guard_tests` e `e2e_exec009` (8/8 execuções seguidas depois da correção do lead abaixo); o git do humano continua funcionando durante e depois da run. |
| X4 | Atalhos `Ctrl-] a`, `e` e `t` funcionando | Testes do `prefix` e validação do lead num PTY real: `Ctrl-] e` mostrou a timeline, `Ctrl-] a` a fila, `Ctrl-] t` a lista de sessões, e as três voltaram ao lead. |
| X5 | README descreve o uso real da v1 | `README.md` conferido contra `--help` (`TASK-B2`) e revisado pelo lead. |

## Correção do lead na revisão final

O e2e falhava de forma intermitente: às vezes o `git branch -f main` **do humano** abortava com `cannot exec '.git/hooks/reference-transaction': No such file or directory`. A causa era o daemon remover o hook quando a última sessão gerenciada terminava; se o git do humano estivesse rodando naquele instante, ele já tinha visto o hook mas não o encontrava na hora de executar. Como o hook não faz nada sem `OCTRYX_ALLOWED_REF`, agora ele **fica instalado** depois do fim das sessões, mantendo o encadeamento com o hook do usuário, do mesmo jeito que o `post-commit`. Os testes foram ajustados para conferir que o git do humano funciona depois do fim e que o hook do usuário continua sendo executado.

## Fechamento da v1

Com a EXEC-009, as Fases 0 a 4 do roadmap estão concluídas. Ficam para depois da v1: o app desktop (Fase 5), o adapter próprio do Cursor, Windows/ConPTY e o sandbox de SO para os workers. Licença: MIT OR Apache-2.0.


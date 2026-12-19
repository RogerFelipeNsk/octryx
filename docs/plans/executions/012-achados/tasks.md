# EXEC-012 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §19 ("Achados das validações reais"), D27, D31, D32; os relatórios [`exec-010-codex-lead.md`](../../../reports/exec-010-codex-lead.md) e [`exec-011-robustez.md`](../../../reports/exec-011-robustez.md).

**Checks padrão:** `scripts/check.sh`. Depois do `git add`, `scripts/check-sensitive.sh`.

## Contexto

- **Hook global quebrado.** Os hooks da config global do harness rodam também nas sessões do Octryx. Na EXEC-010, o hook do usuário `rtk hook codex` resolveu para um binário antigo no PATH e bloqueou todos os comandos de shell do Codex. A tela real do Codex 0.177 ficou assim (cada bloco aparece depois de uma tentativa de comando):

  ```
  • Blocked by hook
    └ error: unrecognized subcommand 'codex'
        tip: a similar subcommand exists: 'claude'
      Usage: rtk hook [OPTIONS] <COMMAND>
      For more information, try '--help'.
  • Hook failed
    └ hook exited with code 127
  ```

  Depois disso o Codex encerrou o turno normalmente (OSC `idle`), e o Octryx não avisou ninguém. O estado da sessão vem de OSC e `notify` (`crates/octryx-adapters/src/codex.rs`, `CodexDetector`); `on_screen` só detecta o pedido de permissão. Modais de inicialização já geram `agents.<id>.startup_dialog` (`crates/octryxd/src/sessions.rs`), que é o modelo de evento a seguir.
- **Diagnóstico do ambiente.** Não há comando que confira o ambiente antes de uma run. Cada adapter já tem `tested_version` e `VersionCheck::compare` (`crates/octryx-adapters/src/adapter.rs`, `claude.rs`, `codex.rs`, `antigravity.rs`). O `octryx status` já faz `system.ping` (com `pid`, `version`, `data_dir`).
- **Confiança de pasta a cada retomada.** Na subida de cada sessão, `collect_missing_trust_entries` (`sessions.rs`) anota as entradas de confiança que ainda não existem. Quando a sessão termina, o Octryx esquece essas entradas (`forget_trust`), e o registro durável da D32 cobre a queda do daemon. Para o lead Codex num diretório não gerenciado, o humano aceita o modal; na pausa, a sessão do lead termina e a entrada é removida; na retomada, o modal volta. É correto para a config do usuário, mas atrapalha o uso: a cada retomada o humano responde de novo.
- **`status` sem a run.** `agent_status` (`sessions.rs`) devolve `AgentStatusResult { sessions }` (`crates/octryx-core/src/api.rs`). O agente não sabe em qual run está.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| R1 | **Aviso de hook quebrado.** O detector do adapter passa a reconhecer na tela as falhas de hook do harness. No Codex: linhas que começam com `• Blocked by hook` ou `• Hook failed`, com a primeira linha do detalhe (`└ ...`) como motivo. O reconhecimento **não muda o estado da sessão** (o turno continua e termina normalmente, e mudar o estado brigaria com OSC e `notify`). Em vez disso, o adapter devolve um sinal separado (por exemplo `ScreenSignal::HookFailure { kind, detail }` ou um método `on_screen_signal`; o worker escolhe e justifica), e o daemon: (a) publica `agents.<id>.hook_failure` com `{kind: "blocked" \| "failed", detail, harness}`; (b) guarda o último aviso na sessão, e `octryx sessions` (tabela e `--json`) mostra uma coluna ou campo `warning` com o motivo; (c) dispara a notificação desktop (`[notify]`) com o id da sessão e o motivo; (d) se a sessão é worker de uma run, publica para o lead uma mensagem do `core` (instrução do runtime, M5): `Sessão <id>: hook do harness falhou (<motivo>). Os comandos de shell dela podem estar bloqueados; avise o humano.` Para não repetir: no máximo um aviso por sessão a cada turno (zera quando a sessão volta a `Busy`), e o mesmo texto de tela já avisado não gera outro aviso. Claude Code e `agy`: o padrão só entra se o lead medir a tela real (L1); sem medição, nada muda neles. |
| R2 | **`octryx doctor`.** Comando novo da CLI, só leitura, roda com ou sem daemon. Saída em tabela (`ok`, `aviso`, `erro`) e `--json`. Código de saída: `0` sem erro, `1` com algum erro; avisos não mudam o código. Verificações: (1) **harnesses** `claude`, `codex`, `agy`, `cursor-agent`: caminho no PATH, versão (`--version`, timeout de 5 s) contra a `tested_version` do adapter (ausente → `aviso`; versão diferente → `aviso`, com as duas versões); (2) **binários duplicados no PATH** para cada harness e para o primeiro token de cada comando de hook global: mais de um executável com o mesmo nome no PATH → `aviso` com todos os caminhos, na ordem em que o PATH os resolve; (3) **hooks globais que vão rodar nas sessões**, lidos de `$HOME/.codex/hooks.json` e de `hooks` em `$HOME/.claude/settings.json` (o formato é JSON; arquivo ausente → nada; JSON inválido → `aviso`): lista evento e comando; comando cujo primeiro token não existe no PATH → `erro`; (4) **`[notify]`** do `octryx.toml` do diretório atual, se houver: `command = []` → `ok` (desligado); executável ausente ou sem permissão de execução → `erro`; (5) **daemon**: caminho do socket dentro do limite de 103 bytes (D24), `data_dir` gravável (sem gravar nada além de um arquivo temporário apagado em seguida), daemon vivo (`system.ping` com `pid` e versão) ou parado (`ok`: o daemon sobe sob demanda) e versão do daemon igual à da CLI (diferente → `aviso`); (6) **confiança pendente**: entradas no registro durável da D32 e as mantidas pela R3, com run e caminho (`aviso` se a run já terminou). `HOME` e `PATH` vêm do ambiente, o que permite os testes com pastas temporárias. |
| R3 | **Confiança por run.** A entrada de confiança que uma sessão de uma run criou passa a pertencer à run: quando a sessão termina e a run está em `PAUSING` ou `PAUSED`, a entrada **fica** na config e no registro durável (marcada com o `run_id`), em vez de ser esquecida. Ela é esquecida quando a run chega a `ENDED` (`run.end`), e também na subida do daemon se a run já estiver `ENDED` ou não existir mais. Sessão fora de run, ou run `ACTIVE` em que a sessão terminou sozinha (kill, saída do harness), segue como hoje: esquece no fim da sessão. Numa retomada, a entrada que já existe não é coletada de novo pela sessão nova, mas continua no registro da run, então é esquecida no `end`. `forget_trust` continua idempotente. Isso vale para todas as sessões da run (lead e workers); os worktrees gerenciados já são confiados automaticamente (D27), e a regra só muda quando a confiança é esquecida. |
| R4 | **`run_id` no `status`.** `AgentStatusResult` ganha `run_id: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`), preenchido com a run da sessão do lead (para o lead e para os workers dele). Sessão fora de run → `None`. A tool MCP `status` repassa o campo. O schema gerado é atualizado pelo gerador do projeto, se houver. |

---

## Trilha única (worker `worker-a`)

Caminhos permitidos:
- `crates/**`;
- `README.md`;
- `docs/architecture.md`;
- `schemas/**`, se o schema do contrato for gerado lá.

### TASK-B1 — Aviso de hook quebrado (R1)

**Critérios de aceite**

1. Teste de adapter com a tela real acima (como fixture): o detector do Codex devolve dois sinais (`blocked` com `error: unrecognized subcommand 'codex'` e `failed` com `hook exited with code 127`) e **nenhuma** mudança de estado.
2. Teste de adapter: a mesma tela repetida sem texto novo não gera sinal de novo; um bloco novo depois de `Busy` gera.
3. Teste de daemon com harness falso (adapter Codex com `command` apontando para um script que imprime a tela e a sequência OSC de `working` e `idle`): evento `agents.<id>.hook_failure` publicado, `octryx sessions --json` com o `warning`, notificação disparada (comando de notify de teste que grava num arquivo temporário) e, para worker de run, mensagem do `core` ao lead.
4. A sessão termina o turno em `Idle` normalmente, como hoje.
5. README: no "Inspecting runs" (ou equivalente), o campo `warning` de `octryx sessions` e o motivo mais comum (hook global com binário antigo no PATH; `octryx doctor` ajuda a achar).

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-B2 — `octryx doctor` (R2)

**Critérios de aceite**

1. Teste de CLI com `HOME` e `PATH` temporários:
   - harness falso `codex` que imprime uma versão diferente da testada → `aviso` com as duas versões;
   - dois executáveis `rtk` em pastas diferentes do PATH e um `hooks.json` com `rtk hook codex` → `aviso` de duplicado, com os dois caminhos na ordem do PATH;
   - hook com comando inexistente → `erro` e código de saída `1`;
   - `settings.json` do Claude com JSON inválido → `aviso`, sem quebrar o resto.
2. Teste: `octryx.toml` com `[notify] command = ["/caminho/inexistente"]` → `erro`; com `command = []` → `ok`.
3. Teste: daemon de teste vivo → `ok` com `pid` e versão; sem daemon → `ok` dizendo que sobe sob demanda. Socket acima de 103 bytes → `erro`.
4. Teste: entrada no registro de confiança de uma run `ENDED` → `aviso`.
5. `--json` com uma lista de verificações `{check, status, detail}`. O doctor não grava em `HOME` (o teste confere que a pasta temporária de `HOME` não mudou: lista de arquivos e conteúdo antes e depois).
6. README: seção curta do `octryx doctor` (quando usar, o que confere, códigos de saída).

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B3 — Confiança por run (R3)

**Critérios de aceite**

1. Teste de daemon com adapter de confiança apontando para config temporária: run com lead (harness falso) → entrada criada → `run.pause` → a entrada continua na config e no registro, com o `run_id` → `run.resume` → nenhuma entrada nova coletada pela sessão nova (o adapter de teste conta quantas vezes o modal seria necessário: só uma por run) → `run.end` → a entrada some da config e do registro.
2. Teste: sessão fora de run → esquecida no fim da sessão (comportamento de hoje).
3. Teste: run pausada, daemon derrubado sem cleanup e subido de novo → a entrada continua (a run não terminou); depois `run.end` → some.
4. Teste: registro com entrada de uma run `ENDED`, na subida do daemon → esquecida.
5. D34 na tabela da §20 do `docs/architecture.md` (R3) e uma linha no "Security model" do README: a confiança dura enquanto a run existe e sai no `end`.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-B4 — `run_id` no `status` (R4)

**Critérios de aceite**

1. Teste de daemon: `agent.status` do lead e de um worker da run → mesmo `run_id`, igual ao do `run.list`. Sessão fora de run → sem o campo.
2. Teste do MCP (`octryx mcp`): a resposta da tool `status` traz o `run_id`.
3. Roundtrip serde do `AgentStatusResult` com e sem o campo, e compatibilidade com o JSON antigo (sem `run_id`).

**Limites:** `max_rounds: 2`, tempo sugerido 30 min.

---

## Tarefas e validação do lead

- **L1 — Telas reais de hook quebrado.** Conferir se o Codex aceita hooks por sessão sem tocar na config global (por exemplo `-c` com a chave de hooks, ou `CODEX_HOME` isolado; o isolado não pode copiar credenciais). Se aceitar, rodar uma sessão real do Codex com um hook que falha e conferir o aviso. Se não aceitar, a prova fica com a fixture da tela real. Medir a tela do Claude Code com um hook quebrado passado por `--settings` numa pasta temporária, com um prompt mínimo; se medido, acrescentar o padrão ao adapter do Claude (pequeno ajuste do lead ou nova rodada do worker).
- **L2 — `octryx doctor` na máquina real.** Rodar e conferir que aponta o `rtk` antigo no PATH usado pelo hook global do Codex (achado da EXEC-010). Conferir que nenhuma config global mudou.
- **L3 — Confiança por run com Codex real.** Lead Codex num repositório temporário fora de worktree gerenciado, com o driver de `scripts/real/` (`pause_resume.py` ou uma variação): o modal de confiança aparece na primeira subida e **não** aparece na retomada; depois do `end`, `ox.py trust-check` limpo.
- **L4 — Fechamento.** Relatório `docs/reports/exec-012-achados.md`, roadmap (§19) e README; suíte inteira fora do sandbox; merge na `main` local, sem push.

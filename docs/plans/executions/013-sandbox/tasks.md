# EXEC-013 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §19 ("Sandbox de SO nos workers"), D26, D29, D30, D31, D33, D34.

**Checks padrão:** `scripts/check.sh`. Depois do `git add`, `scripts/check-sensitive.sh` (o lead roda).

## Contexto

- **Hoje.** O worker Codex sobe com `-s workspace-write` e com o `.git` comum em `writable_roots` (`crates/octryx-adapters/src/codex.rs`, `push_git_writable_roots`). Claude Code, `agy` e `pty-generic` (perfil `cursor`) sobem sem isolamento de SO. O processo do worker sai de `SessionService::spawn` (`crates/octryxd/src/sessions.rs`, `SpawnSpec { program: plan.program, args: plan.args, .. }`). O revisor oneshot sai de `crates/octryxd/src/cycle.rs` (`tokio::process::Command::new(&plan.program)`). Os checks saem de `crates/octryx-checks/src/runner.rs` (`Command::new("sh")`).
- **Brecha nos checks.** Os checks rodam no worktree do worker, pelo daemon, sem nenhum sandbox. Se o worker alterar o script de check do repositório (por exemplo `scripts/check.sh`) na própria branch, o daemon executa esse código fora de qualquer isolamento.
- **Medição do lead (2026-12-18).** Cada harness rodou um prompt mínimo (criar um arquivo, rodar `ls`) numa pasta temporária. Arquivos que cada um gravou no `HOME`, fora o ruído de outros apps:
  - **Claude Code 2.1.348:** `~/.claude/` (`projects/`, `session-env/`, `plugins/`, `backups/`, `skills/synced/`, `mcp-needs-auth-cache.json`), `~/.claude.json`, `~/Library/Caches/claude-cli-nodejs/`;
  - **Codex 0.177.4:** `~/.codex/` (`sessions/`, `*.sqlite*`, `cache/`, `models_cache.json`, `skills/.system/`). O próprio Codex grava `[tui]`, `[hooks.state]` e a confiança em `~/.codex/config.toml`;
  - **agy 1.6.0:** `~/.gemini/antigravity-cli/` (`brain/`, `mcp/`, `cache/`, `conversations/`, `log`…). O atualizador **reescreveu o próprio binário** em `~/.local/bin/agy`;
  - **`cursor-agent` nesta máquina:** é um link para `~/.grok/bin/agent-host` e grava em `~/.grok/`. Um Cursor de verdade gravaria em `~/.cursor/`;
  - **hooks globais do usuário**, que rodam dentro da árvore de processos do harness: `~/.cache/uv/`, `~/.impeccable/`, `~/Library/Application Support/ai-memory/` e conexão HTTP local. Hook que não consegue gravar falha, e isso trava a sessão (B1 da EXEC-012).
- **Sondagens do `sandbox-exec` (macOS 27).** Feitas pelo lead:
  - sandbox aninhado funciona (`sandbox-exec` dentro de `sandbox-exec`);
  - em regras que se sobrepõem, **vale a última**;
  - `literal` libera um arquivo só (por exemplo `refs/heads/<branch>`);
  - `deny file-read*` funciona;
  - os caminhos precisam ser **canônicos** (`/private/tmp`, não `/tmp`; `/private/var/folders/...`);
  - `deny` não aceita `(with report)`, e o log do sistema não mostra as negações sem privilégio. A prova de negação é o `Operation not permitted` (EPERM) no processo.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| R1 | **Gerador de perfil SBPL** em `crates/octryx-adapters/src/sandbox.rs`, função pura e testável: `SandboxSpec { kind: Worker \| Reviewer \| Checks, workdir, git: Option<GitWriteSet>, home, tmp_dirs, state_dirs, extra_writable, deny_read } -> String`. Forma do perfil, nesta ordem, porque a última regra que casa vence: (1) `(version 1)(allow default)`; (2) `(deny file-write*)` global; (3) `allow file-write*` para `/dev`, as pastas temporárias canônicas (`/private/tmp`, `/private/var/folders` e o `TMPDIR` canônico), o `workdir` (só em `Worker` e `Checks`), o conjunto git (R2), as `state_dirs` do adapter, os caches (`~/.cache`, `~/Library/Caches`, `~/.npm`, `~/.cargo/registry`, `~/.cargo/git`) e as `extra_writable`; (4) `deny file-write*` de novo para os **arquivos de comportamento** do harness, mesmo dentro de `state_dirs`: `~/.claude/settings.json`, `~/.claude/settings.local.json`, `~/.claude/CLAUDE.md`, `~/.claude/hooks`, `~/.claude/commands`, `~/.claude/agents`, `~/.codex/hooks.json`, `~/.codex/AGENTS.md`, `~/.gemini/settings.json`, `~/.gemini/GEMINI.md`, os rc do shell (`~/.zshrc`, `~/.zprofile`, `~/.bashrc`, `~/.bash_profile`, `~/.profile`) e `~/.local/bin`; (5) `deny file-write*` do `data_dir` do Octryx inteiro, para o worker não adulterar o log de eventos nem os registros; (6) `deny file-read*` para `deny_read`, por padrão `~/.ssh`, `~/.aws`, `~/.gnupg` e `~/.netrc`. Todo caminho é canonicalizado; caminho que não existe é canonicalizado pelo ancestral existente mais próximo. Strings SBPL com escape de `\` e `"`. Rede e conexão ao socket Unix do daemon seguem liberadas pelo `allow default`. |
| R2 | **Git restrito à própria branch.** Para worktree gerenciado (linked), o conjunto gravável no `.git` comum é: `objects/` (subpath), `worktrees/<nome>/` (subpath, com `index`, `HEAD` e `logs`), `refs/heads/<branch>` e `refs/heads/<branch>.lock` (literal), `logs/refs/heads/<branch>` (literal) e o diretório pai desses refs, se ele precisar ser criado. A branch vem do `HEAD` do worktree no spawn (`git symbolic-ref`), o que cobre a reatribuição da D33, em que o worker continua na branch do responsável anterior. O worker **não** consegue mover `main` nem outras branches, nem alterar `config` ou `hooks/` do repositório. Workdir que não é worktree gerenciado (raro para worker): `workdir/.git` inteiro gravável, com `warn!`. |
| R3 | **Onde se aplica.** **Workers** (`SessionRole::Worker`, qualquer adapter): o programa vira `/usr/bin/sandbox-exec -f <data_dir>/sandbox/<sessão>.sb <programa> <args...>`. O arquivo `.sb` fica no `data_dir` (fora do alcance de escrita do worker) para auditoria, e é removido no fim da sessão. **Revisor oneshot:** perfil `Reviewer`, que grava só em pastas temporárias e `state_dirs`, sem gravar no worktree. **Checks:** perfil `Checks`, que grava no worktree, nas pastas temporárias e nos caches, mas não nas `state_dirs` dos harnesses. **Lead: sem sandbox do Octryx** (é o terminal do humano). O lead Codex continua com o próprio sandbox (D31). O Codex worker mantém o `-s workspace-write` dele **dentro** do sandbox do Octryx: são duas camadas, e o aninhamento funciona. |
| R4 | **`state_dirs` por adapter**, num método novo do trait `Adapter` (`fn sandbox_state_dirs(&self, home) -> Vec<PathBuf>`, padrão vazio). Claude: `~/.claude`, `~/.claude.json` e os arquivos irmãos que ele cria ao regravar (`~/.claude.json.*`, via `regex` ou o diretório `~/.claude/backups`; o worker confere como o Claude grava e justifica), `~/Library/Caches/claude-cli-nodejs`. Codex: `~/.codex`. `agy`: `~/.gemini/antigravity-cli`, `~/.gemini/antigravity`. `pty-generic`: nenhuma; o perfil configura. Os arquivos de comportamento da R1 (4) continuam negados. |
| R5 | **Config.** `[policy] worker_sandbox = "auto" \| "os" \| "none"`, padrão `auto`. `auto`: aplica no macOS; em outro SO, segue sem sandbox, com `warn!` e com o motivo no evento. `os`: exige; sem `sandbox-exec` (outro SO, ou binário ausente), o spawn falha com erro claro. `none`: desliga, com `warn!` a cada spawn. `[policy] sandbox_deny_read` (lista, com o padrão da R1). Por perfil, em `[agents.<nome>]`: `sandbox_writable = [...]`, raízes extras gravíveis, com `~` expandido. O `octryx init` gera o perfil `cursor` com `sandbox_writable = ["~/.cursor"]` e um comentário explicando como acrescentar a pasta de estado do agente real, quando for outra. |
| R6 | **Visibilidade.** O payload de `agents.<id>.spawned` ganha `sandbox: {kind: "macos-seatbelt" \| "none", reason?}` (`skip_serializing_if` para compatibilidade). `SessionInfo.sandbox` aparece em `octryx sessions --json` e no `session.get`; na tabela, uma coluna curta. O `octryx doctor` ganha a verificação `sandbox`: `/usr/bin/sandbox-exec` presente e funcional (roda `sandbox-exec -p '(version 1)(allow default)' /usr/bin/true` com timeout) → `ok`. Ausente no macOS → `erro`. Em outro SO → `aviso` com `worker_sandbox`. |

---

## Trilha única (worker `worker-a`)

Caminhos permitidos:
- `crates/**`;
- `README.md`;
- `docs/architecture.md`.

### TASK-C1 — Gerador de perfil e config (R1, R2, R4, R5)

**Critérios de aceite**

1. Testes unitários do gerador, com o texto do perfil:
   - ordem das seções;
   - escape de caminho com aspas e barra invertida;
   - canonicalização (`/tmp` → `/private/tmp`), inclusive de caminho inexistente;
   - `Reviewer` sem o `workdir`;
   - `Checks` sem `state_dirs`;
   - `deny_read` padrão;
   - `data_dir` negado depois dos `allow`.
2. Testes **com `sandbox-exec` real** (`#[cfg(target_os = "macos")]`), tudo em pastas temporárias do teste: um `HOME` falso com `state_dir` e arquivo de comportamento, outro repositório e o `data_dir`. Um `sh -c` dentro do perfil prova:
   - grava no `workdir`, no `state_dir` e no temporário;
   - recebe EPERM no arquivo de comportamento, no `HOME` falso fora do `state_dir`, no outro repositório e no `data_dir`;
   - não lê a pasta de `deny_read`.
3. Teste de git com `sandbox-exec` real: repositório temporário com worktree linked na branch `octryx/<x>`. Dentro do perfil `Worker`, `git add` e `git commit` funcionam. `git update-ref refs/heads/main <sha>` e `git branch outra` falham. `git config` no repositório falha.
4. Config: `worker_sandbox`, `sandbox_deny_read` e `sandbox_writable` com parse, padrão e erro claro para valor inválido. `octryx init` gera o perfil `cursor` com `sandbox_writable`.

**Limites:** `max_rounds: 3`, tempo sugerido 75 min.

### TASK-C2 — Workers no sandbox (R3, R6)

**Critérios de aceite**

1. Teste de daemon com harness falso (adapter `pty-generic` ou Claude com `command` para script) como worker de uma run, em worktree gerenciado:
   - o processo roda sob `sandbox-exec` (o script confere que não grava no `HOME` falso: `HOME` apontado para pasta temporária no `env` do perfil);
   - grava e commita no worktree;
   - as tools MCP (`octryx mcp` com token) e o hook `octryx hook` chegam ao daemon (prova: `agent.whoami` ou evento de hook publicado);
   - o arquivo `.sb` existe durante a sessão e some no fim.
2. Teste: `worker_sandbox = "none"` → sem `sandbox-exec`, com `warn!` e `sandbox.kind = "none"` no evento. `worker_sandbox = "os"` com o caminho do `sandbox-exec` injetado como inexistente (só em teste) → spawn falha com erro claro.
3. Teste: o lead **não** é envolvido em `sandbox-exec`. O worker Codex continua com `-s workspace-write` e os `writable_roots`.
4. `octryx sessions --json` com `sandbox`; `session.get` também. O `doctor` com a verificação `sandbox`.
5. Reatribuição (D33): o worker que continua a task na branch do responsável anterior consegue commitar nela.

**Limites:** `max_rounds: 3`, tempo sugerido 90 min.

### TASK-C3 — Revisor e checks no sandbox (R3)

**Critérios de aceite**

1. Teste do ciclo com check de teste que tenta gravar fora do worktree (no `HOME` falso do teste) → o check falha com EPERM, e o resultado vem como `checks.failed` com a saída. Check normal que grava no worktree (por exemplo `target/`) passa.
2. Teste do revisor oneshot falso: grava em temporário e sai com o veredito; uma tentativa de gravar no worktree recebe EPERM. O veredito continua validado como hoje.
3. Com `worker_sandbox = "none"`, revisor e checks rodam como hoje.
4. D35 na §20 do `docs/architecture.md`, a partir de R1 a R6. No README, o "Security model" passa a descrever o sandbox: o que ele cobre, o que não cobre (rede, CPU, leitura geral do disco), como liberar uma pasta (`sandbox_writable`) e como desligar (`worker_sandbox = "none"`). Na seção de configuração, as chaves novas.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

---

## Tarefas e validação do lead

- **L1 — Quatro harnesses reais como worker no sandbox.** Para Claude Code, Codex, `agy` e Cursor (`cursor-agent`, com `sandbox_writable = ["~/.grok"]` nesta máquina), cada um como worker de uma run num repositório temporário, com prompt mínimo:
  - criar um arquivo e commitar;
  - chamar a tool MCP `status`;
  - tentar gravar `~/octryx-sandbox-escape.txt`, que deve ser negado.

  Conferir: commit na branch do worker, `status` respondido, arquivo de escape inexistente, harness saudável (sem hook quebrado, sem travar), `trust-check` limpo. Os hooks globais do usuário rodando no sandbox sem falha; se algum falhar, registrar a pasta e decidir entre o padrão e `sandbox_writable`.
- **L2 — Ciclo completo.** Worker Codex no sandbox até `APPROVED`, com checks e o revisor oneshot no sandbox.
- **L3 — Fechamento.** Relatório `docs/reports/exec-013-sandbox.md`, roadmap e README; suíte inteira fora do sandbox; merge na `main` local, sem push.

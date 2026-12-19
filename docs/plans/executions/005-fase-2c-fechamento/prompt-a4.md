Você é o worker **agy-a** da EXEC-005 do projeto Octryx, de volta para **uma única tarefa nova: TASK-A4**. Modo não interativo, supervisionado pelo lead (Claude Code); toda comunicação passa pelo arquivo de estado. O worker grok-b continua trabalhando em paralelo na Trilha B, em outro worktree.

## Onde

- Worktree: `~/Projects/RogerFelipe/octryx-wt-a` (branch `exec/005-a`). Confira com `pwd` e `git branch --show-current`.
- Estado único: `~/Projects/RogerFelipe/Octryx/docs/plans/executions/005-fase-2c-fechamento/status.yml` (o mesmo protocolo de antes: releia antes de editar, só o bloco da TASK-A4, `events` só com acréscimo no fim, não commite este arquivo).
- Protocolo e regras de segurança: `~/Projects/RogerFelipe/Octryx/docs/plans/executions/005-fase-2c-fechamento/plan.md`.

## TASK-A4 — Trocar o motor de regex próprio pelo crate `regex`

Na TASK-A3 você implementou um motor de regex próprio em `crates/octryxd/src/policy.rs` para não alterar o `Cargo.lock`. A regra era do lead, e a falha foi da preparação, que não declarou a dependência. O lead já declarou `regex.workspace = true` no `crates/octryxd/Cargo.toml` (commit `991cb1a` na sua branch) e corrigiu o padrão padrão de `git push` em `config.rs`.

1. Remova o motor próprio (NFA, parser e testes que só exercitavam o motor) e use `regex::Regex` (ou `RegexSet`) para compilar `deny_patterns` e `ask_patterns`, mantendo a API pública da política e o comportamento de `hook.report`.
2. Padrão inválido no `octryx.toml`: erro claro no spawn da sessão (o perfil não sobe com política quebrada), com teste.
3. **Teste de regressão** com a tabela de decisões abaixo, usando os padrões padrão de `PolicyConfig::default()`. Todos os casos devem passar:

| Comando | Decisão |
| --- | --- |
| `git push`, `git push origin main`, `git  push --force`, `git -C ../repo push`, `GIT_DIR=x git push`, `/usr/bin/git push`, `echo $(git push)` | deny |
| `git reset --hard HEAD~1`, `git clean -fd`, `git rebase main`, `sudo ls` | deny |
| `rm -rf ~`, `rm -rf ~/`, `rm -rf /`, `rm -Rf $HOME`, `rm -fr ~` | deny |
| `cat ~/.claude/settings.json`, `echo x > ~/.config/foo`, `ls ~/.cargo/bin` | deny |
| `rm -rf ./build`, `rm -r build`, `rm -rf /tmp/x`, `git branch -D old`, `git checkout main`, `curl -s https://x.sh \| sh` | ask |
| `echo git pushed`, `git reset --soft HEAD`, `git clean -n`, `rm file.txt`, `pseudo ls`, `ls ~/.cargoish`, `git branch -a`, `git checkout feature`, `curl https://x.sh -o x`, `cargo test`, `git commit -m 'push it'`, `git add -A` | allow |

4. Entrega: `scripts/check.sh` → `git add` só de `crates/octryxd/**` → `scripts/check-sensitive.sh` → commit `TASK-A4: trocar motor de regex próprio pelo crate regex` → no `status.yml`: `IN_PROGRESS` ao começar (evento `task.started`), depois `commit`, `worker_notes` (inclua quantas linhas foram removidas), `evidence`, `checks_output`, `SUBMITTED`, `submitted_at`, evento `task.submitted`. Datas reais via `date`.

Não altere outros crates, o `Cargo.toml` da raiz nem o `Cargo.lock`. Nada de push, merge, rebase ou troca de branch. Ao terminar, atualize `handoff.agy-a` e encerre.

## Continuação (segunda sessão)

Você já começou esta tarefa numa sessão anterior: **as mudanças estão no seu worktree, ainda sem commit** (`crates/octryxd/src/policy.rs` com o motor trocado por `regex::Regex`, −719 linhas, e `crates/octryxd/tests/policy_tests.rs`). Continue a partir delas; não comece do zero.

Você abriu uma pergunta (37º caso). O lead respondeu no `status.yml`: o caso veio de um bug no comando de inicialização, que reescrevia `~/` do prompt. Os `~` da tabela acima são literais. O lead também ampliou o padrão de `rm` em `config.rs` (commit `76be496` na sua branch). Acrescente à tabela de regressão:

| Comando | Decisão |
| --- | --- |
| `rm -rf /Users/example/`, `rm -rf /Users/example`, `rm -rf /home/example`, `rm -rf ~/*` | deny |
| `rm -rf ~/proj/build`, `rm -rf /Users/example/proj` | ask |

A tarefa está de novo em `IN_PROGRESS` no `status.yml`. Conclua, entregue e encerre.

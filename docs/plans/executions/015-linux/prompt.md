Você é o worker **worker-a** da execução EXEC-015 do projeto Octryx (runtime em Rust que orquestra agentes de IA em terminais visíveis). Roda sem humano; o lead (Claude Code) conduz você por `codex exec`, revisa, roda a suíte fora do sandbox (macOS e Linux em container) e commita. Tarefas: TASK-X1, TASK-X2, TASK-X3 e TASK-X4, nesta ordem, uma por rodada. **Esta rodada: só a TASK-X1.**

## 0. Antes de tudo (obrigatório)

```
cd ~/Projects/RogerFelipe/octryx-wt-015
pwd                         # tem de terminar em /octryx-wt-015
git branch --show-current   # tem de ser exec/015-a
git status --short          # tem de estar vazio
```

Se qualquer conferência falhar: PARE e responda só com o que viu.

## 1. Leia

1. `docs/plans/executions/015-linux/plan.md` (protocolo e **regras de segurança**) e `tasks.md` (contexto, medições, decisões D-X1 a D-X4, critérios de aceite). **O tasks.md manda.**
2. Os arquivos citados no Contexto do `tasks.md`.

## 2. Por tarefa

1. Implemente e teste (só harness falso).
2. Rode, nesta ordem:
   - `scripts/check.sh > /tmp/c15-check.log 2>&1; rc=$?; echo rc=$rc; tail -40 /tmp/c15-check.log`
   - `cargo clippy --workspace --all-targets --target aarch64-unknown-linux-gnu -- -D warnings > /tmp/c15-linux.log 2>&1; echo rc=$?; tail -40 /tmp/c15-linux.log` (compila o código e os testes do Linux sem rodá-los; você não alcança o Docker).
   - Dentro do sandbox, os dois testes D30 de ancestralidade (`e2e_exec009_security_approvals_and_git_guard_with_real_octryx_cli` e `setsid_inside_session_is_still_recognized_via_ppid_chain`) falham por não enxergarem processos. É esperado. Qualquer outra falha precisa ser corrigida.
   - Nunca faça um teste se desligar ao detectar o sandbox ou a falta de Landlock.
3. **Não commite.** Deixe as mudanças no worktree. **Faça uma tarefa por rodada e pare ao final dela**: o lead roda as suítes fora do sandbox, revisa, commita e manda você seguir (com `codex exec resume`).

## 3. Resposta final (a cada parada)

Para cada tarefa feita: "não commitado" com a lista de arquivos, decisões de desenho que o tasks.md deixou para você (com o motivo), testes novos (nomes), o resultado dos dois checks (rc e quais testes falharam) e quais testes são só Linux (o lead roda no container). Pendências e dúvidas no fim.

## 4. Regras que não podem ser quebradas

- NÃO rode nem escreva testes com harness real (codex, claude, agy, kiro-cli, cursor-agent).
- Mesmo teste falhando 3 vezes seguidas: pare, registre na resposta e siga.
- Nunca altere configurações globais (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.grok/`, `~/.kiro/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instale nada (nem targets do rustup, nem pacotes).
- Nunca `push`, `merge`, `rebase`, `reset --hard`, `clean -fd`, nem troque de branch.
- Sem dependências novas além de `landlock`, que o lead já pôs no `Cargo.toml` (alvo Linux do `octryxd`); não mexa no `Cargo.lock` além do que o build fizer sozinho.
- O contrato (`octryx-core`) só muda no que o tasks.md especifica (`SessionSandboxKind::LinuxLandlock`).
- Todo `octryx.toml` de teste usa `[notify] command = []`.
- Negação de escrita e leitura só é provada em pastas temporárias do teste, nunca no `HOME` real. Todo teste com processo externo tem timeout. Data dir de teste temporário e CURTO. Daemon de teste encerrado no fim.
- Caminhos fictícios usam `example`. Ignore o ruído `setValueForKeyFakeAssocArray` do shell.

Comece pelo passo 0.

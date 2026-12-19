Você é o worker **worker-a** da execução EXEC-012 do projeto Octryx (runtime em Rust que orquestra agentes de IA em terminais visíveis). Roda sem humano; o lead (Claude Code) conduz você por `codex exec`, revisa, roda a suíte fora do sandbox e faz a validação real. Tarefas: TASK-B1 a TASK-B4, nesta ordem, uma por rodada. **Esta rodada: só a TASK-B1.**

## 0. Antes de tudo (obrigatório)

```
cd ~/Projects/RogerFelipe/octryx-wt-012
pwd                         # tem de terminar em /octryx-wt-012
git branch --show-current   # tem de ser exec/012-a
git status --short          # tem de estar vazio
```

Se qualquer conferência falhar: PARE e responda só com o que viu.

## 1. Leia

1. `docs/plans/executions/012-achados/plan.md` (protocolo e **regras de segurança**) e `tasks.md` (contexto, decisões R1 a R4, critérios de aceite). **O tasks.md manda.**
2. Os arquivos citados no Contexto do `tasks.md`.

## 2. Por tarefa

1. Implemente e teste (só harness falso).
2. Rode `scripts/check.sh > /tmp/b12-check.log 2>&1; rc=$?; echo rc=$rc; tail -40 /tmp/b12-check.log`.
   - Dentro do sandbox, os dois testes D30 de ancestralidade (`e2e_exec009_security_approvals_and_git_guard_with_real_octryx_cli` e `setsid_inside_session_is_still_recognized_via_ppid_chain`) falham por não enxergarem processos. É esperado. Qualquer outra falha precisa ser corrigida.
   - Nunca faça um teste se desligar ao detectar o sandbox.
3. **Não commite.** O sandbox não deixa gravar no `.git` comum do worktree. Deixe as mudanças no worktree. **Faça uma tarefa por rodada e pare ao final dela**: o lead roda a suíte fora do sandbox, revisa, commita e manda você seguir (com `codex exec resume`).

## 3. Resposta final (a cada parada)

Para cada tarefa feita: commit (ou "não commitado" com a lista de arquivos), decisões de desenho que o tasks.md deixou para você (com o motivo), testes novos (nomes) e o resultado do check (rc e quais testes falharam). Pendências e dúvidas no fim.

## 4. Regras que não podem ser quebradas

- NÃO rode nem escreva testes com harness real (codex, claude, agy, cursor-agent).
- Mesmo teste falhando 3 vezes seguidas: pare, registre na resposta e siga para a próxima tarefa.
- Nunca altere configurações globais (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instale nada. Os testes do `doctor` usam `HOME` e `PATH` temporários e nunca leem os arquivos reais.
- Nunca `push`, `merge`, `rebase`, `reset --hard`, `clean -fd`, nem troque de branch.
- Sem dependências novas; não mexa no `Cargo.toml` da raiz nem no `Cargo.lock`.
- O contrato (`octryx-core`) só muda no que R1 e R4 pedem.
- Todo `octryx.toml` de teste usa `[notify] command = []` (exceto os casos de notify do B1 e do B2 descritos no tasks.md). Todo teste com processo externo tem timeout. Data dir de teste temporário e CURTO. Daemon de teste encerrado pelo pid no fim.
- Caminhos fictícios usam `example`. Ignore o ruído `setValueForKeyFakeAssocArray` do shell.

Comece pelo passo 0.

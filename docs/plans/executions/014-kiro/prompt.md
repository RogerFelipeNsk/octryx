Você é o worker **worker-a** da execução EXEC-014 do projeto Octryx (runtime em Rust que orquestra agentes de IA em terminais visíveis). Roda sem humano; o lead (Claude Code) conduz você por `codex exec`, revisa, roda a suíte fora do sandbox e faz a validação real. Tarefas: TASK-K1, TASK-K2, TASK-K3 e TASK-M1, nesta ordem, uma por rodada. **Esta rodada: só a TASK-K1.**

## 0. Antes de tudo (obrigatório)

```
cd ~/Projects/RogerFelipe/octryx-wt-014
pwd                         # tem de terminar em /octryx-wt-014
git branch --show-current   # tem de ser exec/014-a
git status --short          # tem de estar vazio
```

Se qualquer conferência falhar: PARE e responda só com o que viu.

## 1. Leia

1. `docs/plans/executions/014-kiro/plan.md` (protocolo e **regras de segurança**) e `tasks.md` (contexto, decisões K1 a K6, M1 e M2, critérios de aceite). **O tasks.md manda.**
2. Os arquivos citados no Contexto do `tasks.md`.

## 2. Por tarefa

1. Implemente e teste (só harness falso).
2. Rode `scripts/check.sh > /tmp/c14-check.log 2>&1; rc=$?; echo rc=$rc; tail -40 /tmp/c14-check.log`.
   - Dentro do sandbox, os dois testes D30 de ancestralidade (`e2e_exec009_security_approvals_and_git_guard_with_real_octryx_cli` e `setsid_inside_session_is_still_recognized_via_ppid_chain`) falham por não enxergarem processos. É esperado. Qualquer outra falha precisa ser corrigida.
   - Nunca faça um teste se desligar ao detectar o sandbox.
3. **Não commite.** O sandbox não deixa gravar no `.git` comum do worktree. Deixe as mudanças no worktree. **Faça uma tarefa por rodada e pare ao final dela**: o lead roda a suíte fora do sandbox, revisa, commita e manda você seguir (com `codex exec resume`).

## 3. Resposta final (a cada parada)

Para cada tarefa feita: commit (ou "não commitado" com a lista de arquivos), decisões de desenho que o tasks.md deixou para você (com o motivo), testes novos (nomes) e o resultado do check (rc e quais testes falharam). Pendências e dúvidas no fim.

## 4. Regras que não podem ser quebradas

- NÃO rode nem escreva testes com harness real (kiro-cli, codex, claude, agy, cursor-agent); no lugar do kiro-cli use um script falso que dispara os hooks com o JSON medido no tasks.md.
- Mesmo teste falhando 3 vezes seguidas: pare, registre na resposta e siga para a próxima tarefa.
- Nunca altere configurações globais (`~/.claude/`, `~/.claude.json`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, rc do shell) nem instale nada. Inclui `~/.grok/`, `~/.kiro/` e `~/Library/Application Support/kiro-cli/`.
- Nunca `push`, `merge`, `rebase`, `reset --hard`, `clean -fd`, nem troque de branch.
- Sem dependências novas; não mexa no `Cargo.toml` da raiz nem no `Cargo.lock`.
- O contrato (`octryx-core`) só muda no que o tasks.md especifica.
- Todo `octryx.toml` de teste usa `[notify] command = []`.
- Testes de sandbox usam o `sandbox-exec` real do macOS com harness falso; negação de escrita só é provada em pastas temporárias do teste, nunca no `HOME` real. Se o `sandbox-exec` aninhado for recusado dentro do seu sandbox, registre os testes que não pôde rodar e siga: o lead roda fora. Todo teste com processo externo tem timeout. Data dir de teste temporário e CURTO. Daemon de teste encerrado pelo pid no fim.
- Caminhos fictícios usam `example`. Ignore o ruído `setValueForKeyFakeAssocArray` do shell.

Comece pelo passo 0.

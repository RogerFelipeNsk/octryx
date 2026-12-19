# EXEC-016 — Ajustes de uso real e pendências dos harnesses

> Fecha o que apareceu usando o Octryx num projeto real (vultus, lead Claude e worker Kiro) e as pendências conhecidas dos harnesses. Pedido do usuário (2026-12-19): blocos 1 e 2 do roadmap curto.

## Objetivo

1. **Tempo da rodada.** O worker e o lead recebem aviso do runtime antes de o `round_timeout` estourar, e a orientação do worker pede commits de progresso e o teste mais estreito durante o trabalho.
2. **Launcher.** Erro claro quando `--resume` recebe algo que não é id de run; some o aviso `env[...] fica vazio no plano`.
3. **Kiro.** Os agentes da sessão não carregam o `mcp.json` global (`includeMcpJson: false`); versão testada passa a 3.13.0 depois da validação real.
4. **Codex com `[policy]`.** Hook `PreToolUse` do Octryx passado por `-c`, com `--dangerously-bypass-hook-trust`, guardado contra hooks de projeto não revisados.
5. **Validações reais do lead:** orientação de papel e aviso ao lead em sessão real; Kiro 3.13.0; Codex com `[policy]`; investigação limitada do cursor-agent.

## Fora do escopo

- agy: a 1.6.1 continua ignorando `enableTerminalSandbox`; sem versão nova, fica documentado.
- Harnesses reais no Linux (precisa de uma máquina Linux com login).
- Fase 5 (app desktop).

## Protocolo

O mesmo da EXEC-015: worker Codex (`gpt-6-luna`, `codex exec`) numa tarefa por rodada no worktree `../octryx-wt-016`, branch `exec/016-a`, sem commitar; o lead roda as suítes macOS e Linux fora do sandbox, revisa, commita e manda seguir.

## Regras de segurança

As da EXEC-015 valem inteiras (sem configs globais, sem instalar nada, sem harness real no worker, sem push/merge/rebase/reset, `[notify] command = []`, 3 falhas iguais e para, negação só provada em pastas temporárias). Mais:

- `--dangerously-bypass-hook-trust` só entra quando o próprio Octryx injeta o hook e o worktree não tem hooks de projeto do Codex (U3). Nunca para o revisor.
- As validações com harness real são do lead, com prompt mínimo, em repositório temporário, e nunca confirmam modal de update, login ou migração.

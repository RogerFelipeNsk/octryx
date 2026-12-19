# EXEC-016 — Ajustes de uso real e pendências dos harnesses

> Correções que o uso real do Octryx (run do vultus) mostrou e pendências dos harnesses: aviso antes do limite de tempo da rodada, `--resume` com erro claro, `[policy]` no Codex e Kiro 3.13 validado. Plano em [`plans/executions/016-uso/`](../plans/executions/016-uso/plan.md). Concluída em 2026-12-19.

Um worker Codex (`gpt-6-luna`, `codex exec -s workspace-write`) implementou uma tarefa por rodada, conduzido pelo lead por `codex exec resume`. O sandbox do worker não abre socket Unix; o lead rodou os testes do daemon e as suítes macOS e Linux a cada rodada, revisou e commitou.

## Tarefas

| Tarefa | Commit | Rodadas | Resultado |
| --- | --- | --- | --- |
| U1 — Aviso antes do limite | `88ebafc` | 2 + ajuste do lead | O watchdog avisa uma vez por rodada quando faltam `min(10 min, 20% do limite)` para o prazo mais próximo (rodada, inatividade ou total). O worker recebe "commite o progresso agora"; o lead recebe o aviso para repassar ao humano. `deadline_warning` é função pura com testes. Orientação do worker: teste mais estreito durante o trabalho, suíte completa antes de entregar, commit a cada etapa. |
| U2 — Launcher e Kiro | `87074e1` | 1 + ajuste do lead | `--resume` com id que não começa com `run-` falha antes de falar com o daemon e aponta `octryx runs` (e `claude --resume` no perfil claude). O aviso `env[...] fica vazio no plano` saiu dos avisos do launcher. Agentes do Kiro com `includeMcpJson: false` (ver Achados). |
| U3 — `[policy]` no Codex | `00f1743` | 1 + ajustes do lead | Lead e worker recebem `-c hooks.PreToolUse=[...]` com `octryx hook codex PreToolUse` e `--dangerously-bypass-hook-trust`. Deny sai com 2 e o motivo no stderr. Com hooks de projeto do Codex no worktree, nada é injetado e a sessão avisa. Revisor sem hook e sem flag. D38. |
| L1 — Validações reais (lead) | `53f0ac5`, `51db281` | — | Ver abaixo. |

Correções do lead na revisão:

- **U1.**
  - **Testes.** A rodada 1 veio sem testes; a 2 trouxe os pedidos.
  - **Teste do watchdog.** O relógio manual avançava além do prazo de uma vez, então o watchdog bloqueava sem passar pela janela de aviso. Agora avança em duas etapas, e o filtro olha o texto, porque o lead também recebe a mensagem de "bloqueada" com o mesmo `task_id`.
- **U2.** A dica `claude --resume` aparecia em todo perfil; agora só no claude.
- **U3.**
  - **Guarda incompleta.** `.codex/config.toml` com `[[hooks.PreToolUse]]` (array de tabelas) ou chave pontuada `hooks.X = ...` não era detectado, e a flag de confiança passaria. Corrigido, com testes dos dois casos e de um `config.toml` sem hooks.
  - **Teste do daemon.** O teste com `codex` falso nunca tinha rodado (o sandbox do worker não abre socket). Faltava o repositório git, e o JSON do script estava com chaves dobradas. Corrigido, com o payload real medido.
- **Fora das tarefas.**
  - **Corrida no daemon (`3a18be1`).** Um lead rápido podia chamar `run.end` antes de a run entrar em memória ("run não encontrada", 1 em 4 no Linux). A run passa a entrar no mapa antes do spawn do PTY e sai em toda falha posterior.
  - **Teste instável (`cfe9f90`).** As duas notificações de aprovação são gravadas em paralelo; o teste esperava só o arquivo existir (1 em 5 no Linux).

## Validações do lead

| Validação | Resultado |
| --- | --- |
| Suíte macOS | 406/0; clippy limpo. |
| Suíte Linux (`scripts/linux/check.sh`) | 403/0. |
| Codex real como worker (`sandbox-workers.sh codex`) | Commit, MCP e Seatbelt ok. O hook roda em todo comando; `ls ~/.codex` negado pela política padrão e o Codex mostra "Blocked by hook". |
| Ciclo real do Codex (`sandbox-workers.sh cycle`) | APPROVED. O lead recebeu do runtime a mensagem de "aprovada"; os comandos do lead passaram pelo hook (5 allow, 1 deny). |
| Kiro 3.13.0 como worker | Commit, MCP e Seatbelt ok. |
| Ciclo real do Kiro (`OCTRYX_CYCLE_HARNESS=kiro`) | APPROVED. `KIRO_TESTED_VERSION` passou a 3.13.0. |

## Achados

- **O briefing muda o comportamento do worker real.** Sem `.octryx/task.json`, o Codex recusa commitar ("não há allowed_paths"), e recusa `git push` por instrução antes de o hook ver o comando. O roteiro real passou a criar um contrato mínimo, como o que todo worker recebe, e a provar a política com um comando que o agente aceita rodar.
- **A política padrão bloqueia leituras de `~/.codex`, `~/.claude` e afins.** O AGENTS.md global do Codex manda ler `~/.codex/RTK.md`, e esse `cat` é negado em toda sessão Codex. A regra existe para proteger escrita na configuração global, mas o padrão casa qualquer menção. A sessão segue, mas o agente perde a instrução. Fica para decisão do humano (ver Pendências).
- **`includeMcpJson: false` não resolve o aviso do metabase no Kiro 3.13.** O esquema aceita a chave, mas os logs da sessão (`~/.kiro/logs/*/mcp.log`) mostram o motor v3 carregando o `~/.kiro/settings/mcp.json` mesmo assim; o metabase falha com `Unauthorized` e fecha, sem afetar a sessão. A chave fica, inofensiva. Um agente com `includeMcpJson` e `useLegacyMcpJson` juntos é rejeitado pelo Kiro.

## Pendências

- **Regra de `~/.codex` e afins.** Restringir o padrão a escrita (redirecionamento, `rm`, `mv`, `cp` para lá) ou liberar leitura de arquivos de instrução. Decisão de política, do humano.
- **Metabase no Kiro.** Sem saída pelo agente da sessão; o humano pode marcar o servidor como `disabled` no próprio `mcp.json` se o aviso incomodar.
- **cursor-agent.** A investigação da TUI que ignora entrada por attach numa pasta nova não foi feita nesta execução.
- **Harnesses reais no Linux.** Seguem sem validação, como na EXEC-015.

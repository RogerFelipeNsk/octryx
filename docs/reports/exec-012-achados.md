# EXEC-012 — Achados das validações reais

> Execução curta que fecha os achados das validações reais da EXEC-010 e da EXEC-011. Plano em [`plans/executions/012-achados/`](../plans/executions/012-achados/plan.md). Concluída em 2026-12-18.

Um worker Codex (`gpt-6-luna`, `codex exec -s workspace-write`) implementou uma tarefa por rodada, conduzido pelo lead por `codex exec resume`. O sandbox do Codex não deixa o worker gravar no `.git` comum do worktree, então o lead rodou a suíte fora do sandbox e fez um commit por tarefa.

## Tarefas do worker

| Tarefa | Commit | Rodadas | Resultado |
| --- | --- | --- | --- |
| B1 — Aviso de hook quebrado | `ea7a107` | 1 | O detector do Codex devolve `ScreenSignal` separado da mudança de estado: o turno termina em `Idle` como antes. O daemon publica `agents.<id>.hook_failure`, guarda o `warning` na sessão (projeção durável e `octryx sessions`), notifica o humano e avisa o lead quando é worker de run. Um aviso por turno; texto já avisado não repete. |
| B2 — `octryx doctor` | `ba35cce` | 2 | Diagnóstico só leitura, com e sem daemon: harnesses e versões testadas, hooks globais do Codex e do Claude, binários duplicados no PATH (com tamanho e data), `[notify]`, socket, `data_dir`, daemon e confiança pendente. Tabela enxuta, `--verbose` e `--json`. Saída `1` só com erro. |
| B3 — Confiança por run | `bc88071` | 1 + ajuste do lead | O registro durável da D32 ganhou `run_id`. Sessão que termina com a run em `PAUSING`/`PAUSED` mantém a confiança; `run.end` a esquece; a subida do daemon esquece só a de run `ENDED` ou inexistente. D34. |
| B4 — `run_id` no `status` | `9f5ee78` | 1 | `AgentStatusResult.run_id` opcional, compatível com o JSON antigo; a tool MCP `status` o repassa. |

Correções do lead na revisão:

- **B2, rodada 2.** Rodando na máquina real, o `doctor` mostrou quatro problemas de uso:
  - falso `erro` quando o `data_dir` ainda não existe (o daemon o cria na primeira subida);
  - falso duplicado quando o mesmo diretório aparece duas vezes no PATH;
  - faltava como distinguir o binário antigo sem executá-lo;
  - tabela com mais de 20 linhas `ok` de hooks.
  O worker corrigiu os quatro.
- **B3.** O teste de integração falhou 3 vezes no sandbox, e o worker parou, como manda o protocolo. A falha era do teste: o script falso gravava a chave com o caminho canônico (`/private/var/...`) e o adapter de teste registrava `/var/...`. O lead canonicalizou o caminho no teste; o código estava certo.

Suíte final fora do sandbox: **334 testes, 0 falhas**, sem daemons órfãos.

## Validações do lead

### L1 — Tela real de hook quebrado

O Codex 0.177.4 não aceita hook por sessão sem tocar na config global:
- o `-c hooks.PreToolUse=[...]` é ignorado (rodaram só os hooks globais);
- o `.codex/hooks.json` do projeto exige `codex exec --trust`, que grava a confiança na config global.

A prova da B1 fica com a tela real gravada na EXEC-010, usada como fixture.

A medição no Claude Code não foi feita, para poupar a cota. O aviso vale só para o Codex; Claude e `agy` entram quando a tela for medida.

### L2 — `octryx doctor` na máquina real

Saída `0`, com dois avisos:
- `cursor-agent` sem versão testada no adapter;
- **`rtk` duplicado no PATH:** `~/.local/bin/rtk` (14,8 MB, 2026-12-17) antes de `~/.cargo/bin/rtk` (7,7 MB, 2026-07-27).

O segundo é exatamente a causa do hook quebrado da EXEC-010: um binário antigo que o hook global do Codex pode resolver. Claude 2.1.348, Codex 0.177.4 e `agy` 1.6.0 conferem com as versões testadas. As configs globais ficaram iguais antes e depois (`shasum`).

### L3 — Confiança por run com Codex real

`OCTRYX_REAL=1 scripts/real/pause-resume.sh 1 codex`. O `pause_resume.py` passou a contar os modais de confiança e a conferir a confiança durante a pausa.

| Verificação | Resultado |
| --- | --- |
| Modais de confiança na primeira subida | 1 |
| Confiança na config global com a run `PAUSED` | presente |
| Modais de confiança na retomada | **0** (antes da D34: 1 a cada retomada) |
| Pausa com o lead ocupado | 24,5 s |
| `trust-check` depois do `end` | limpo |

## Próximos passos

- Medir a tela de hook quebrado no Claude Code e no `agy` e acrescentar os padrões aos adapters.
- `cursor-agent` sem versão testada: entra com o adapter próprio do Cursor (trilha Harnesses).
- O worker Codex continua sem commitar dentro do próprio sandbox. Isso entra junto com o sandbox de SO nos workers.

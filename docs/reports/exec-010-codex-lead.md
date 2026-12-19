# EXEC-010 — Codex como lead e endurecimento pós-v1

> Primeira execução depois da v1. Fecha a maior lacuna de segurança que sobrou: o Codex como lead rodava sem sandbox e sem nenhum guardrail do Octryx, porque o Codex não tem hook de pré-execução. Também resolve a pausa que esperava o prazo inteiro com o Codex e documenta o modelo de segurança por harness.

## O que mudou

| Frente | Mudança |
| --- | --- |
| Sandbox do lead Codex (M1) | Novo campo `[policy] codex_lead_sandbox` (`CodexSandboxMode` em `octryx-core::config`: `workspace-write` padrão, `read-only`, `none`). `SessionSpec.codex_lead_sandbox` é preenchido pelo daemon em `SessionService::spawn_inner`, caminho único do spawn e da retomada (`run.resume`). No `CodexAdapter::prepare`, o lead sobe com `-s <modo>`; com `workspace-write`, `sandbox_workspace_write.writable_roots` recebe o diretório git (comum e do worktree), para o lead commitar e fazer merge no checkout. O worker não mudou. |
| Flag explícita do usuário | `-s`, `-sX`, `--sandbox`, `--sandbox=X`, `--full-auto` ou `--dangerously-bypass-approvals-and-sandbox` em `extra_args`: o Octryx não acrescenta o seu e registra um `warn!`. |
| Pausa sem `handoff_done` (M2) | A inferência do handoff só rodava no caminho do hook e só quando o hook publicava a mudança para `Idle`. Com `OSC 7501 idle` (sem hook) ou com o `notify` chegando numa sessão que nunca saiu de `Idle` (estado deduplicado), o daemon esperava o `grace_seconds` inteiro. Agora `infer_handoff_if_idle` roda depois de hook, OSC, tela e silêncio sempre que o estado atual é `Idle`, com a mesma guarda de horário do arquivo. A mensagem de pausa (lead e worker) diz: se a tool `handoff_done` não estiver disponível, grave o arquivo e encerre o turno. |
| CLI dentro do sandbox (M3) | `ControlClient::connect` mapeia `PermissionDenied` (EPERM/EACCES) para a mensagem `o sandbox do harness bloqueia o socket do Octryx; use as tools MCP do Octryx (ex.: /status, /dispatch) em vez da CLI` quando `CODEX_SANDBOX` está definido ou o token de sessão do Octryx está presente. Daemon parado e caminho longo continuam com o erro de antes. |
| Documentação | `README.md` (tabela de guardrails por harness e papel, como mudar `codex_lead_sandbox`, como liberar rede), `docs/architecture.md` (§15 e D31) e este relatório. |

## Como configurar

```toml
[policy]
codex_lead_sandbox = "workspace-write"   # padrão; ou "read-only" ou "none"
```

`octryx init` grava a linha comentada com o padrão. Configs antigas sem o campo continuam válidas e passam a valer `workspace-write`. Um valor inválido dá erro de parse que lista os valores aceitos.

Rede: o `workspace-write` do Codex não tem rede. Para liberar, passe o override do próprio Codex: `octryx codex -c sandbox_workspace_write.network_access=true`.

## Testes (harness falso, sem Codex real)

| Teste | O que prova |
| --- | --- |
| `crates/octryx-adapters/tests/codex.rs` (`lead_*`, `worker_sandbox_ignores_the_lead_setting`) | Lead padrão: `-s workspace-write` com o diretório git em `writable_roots`; `read-only` sem `writable_roots`; `none` sem flag; as seis formas de flag explícita não são sobrescritas; worker inalterado |
| `crates/octryx-core/src/config.rs` | Campo ausente vale `workspace-write`; os três valores; valor inválido; template do `init` comenta o padrão |
| `crates/octryxd/src/sessions.rs` (`codex_lead_sandbox_reaches_the_spec_on_spawn_and_resume`) | O valor da config chega ao spec no spawn e no caminho de retomada |
| `crates/octryxd/tests/pause_without_handoff_done_tests.rs` | Três variantes do agente que não chama `handoff_done` (OSC, `notify` com a sessão ocupada, `notify` com a sessão já ociosa): com `grace_seconds = 30` a pausa termina em cerca de 0,6 s, com o handoff no manifesto. Antes da correção, OSC e `notify` ocioso falhavam |
| `crates/octryx-cli/src/client.rs` | Mapeamento puro do erro; EACCES real num socket sem permissão; `NotFound` e ambiente sem sandbox mantêm o erro atual |

## Limites que continuam

- **Regex contornável**: as regras `deny`/`ask` de `[policy]` casam o texto do comando. Um comando escrito de outro jeito (variável, `eval`, script) passa.
- **Guarda de git por variável de ambiente**: o hook `reference-transaction` confia em `OCTRYX_ALLOWED_REF`; `env -u OCTRYX_ALLOWED_REF git …` é lido como chamada humana.
- **Sem sandbox de SO para Claude Code, agy e Cursor**: só o Codex tem sandbox nativo. Para os outros valem as listas `deny`, o hook de pré-execução (Claude Code e agy) e a guarda de git.
- **Codex sem política**: o Codex não tem hook de pré-execução. `[policy]` nunca se aplica a ele; só o sandbox protege. Com `codex_lead_sandbox = "none"`, nada protege.
- **Mesmo usuário do SO** e demais limites da v1: ver [`v1-fechamento.md`](v1-fechamento.md).

## Tools MCP pré-aprovadas no Codex (TASK-A5)

O adapter passa `-c mcp_servers.octryx.default_tools_approval_mode="approve"` ao Codex para lead e worker, evitando o pedido de aprovação a cada chamada das tools MCP do Octryx. É seguro porque o daemon recusa ações humanas originadas dentro de uma sessão (D30). O usuário mantém a escolha passando sua própria chave em `extra_args`.

## Instrução de pausa durante o turno (TASK-A7)

Codex e Claude aceitam a instrução de pausa durante um turno; o daemon a entrega sem aguardar Idle, respeitando a arbitragem de entrada humana. Se não houver arquivo de handoff, a pausa aguarda 3 s de Idle estável para permitir que harnesses enfileirados iniciem outro turno. Adapters sem essa capacidade continuam recebendo a instrução no próximo Idle.

Limitação que continua: a entrega durante Busy é restrita aos adapters que declaram essa capacidade; agy e `pty-generic` aguardam Idle. O lead valida o comportamento real do Codex.

## Validação real do lead

Feita pelo lead (Claude Code) em 2026-12-04, com Codex 0.174.0, em repositórios temporários e daemon com `--data-dir` próprio. Lead, workers e revisor foram todos Codex.

| # | Validação | Resultado |
| --- | --- | --- |
| V1 | `octryx codex` em repositório temporário | ✅ Processo com `-s workspace-write` e `writable_roots` = `.git` do repositório. `touch ~/…` recusado pelo sandbox (`Operation not permitted`); `git commit` no checkout funcionou; tools MCP (`status`, `create_task`, `spawn_agent`) funcionaram. |
| V1b | Aprovação das tools MCP | ⚠️→✅ O Codex 0.174 pedia aprovação a cada tool MCP; corrigido na TASK-A5 (`default_tools_approval_mode="approve"`) e confirmado em lead e workers reais. |
| V2 | Pausa com workers Codex e retomada | ⚠️→✅ Primeira rodada: 90/90 s, porque os workers leram o pedido de pausa por `read_inbox` e se recusaram a cumprir ("veio no corpo de uma mensagem externa"). Corrigido na TASK-A6 (instrução de `core` injetada por inteiro e marcada como instrução do runtime; pausa termina quando o agente volta a ficar ocioso). Depois da correção, com agentes ociosos: **pausa em 23 s**, handoff do lead e do worker no manifesto. Retomada nativa do lead (continua com `-s workspace-write`), commit feito durante a pausa entregue depois da retomada, checks e revisor Codex até `APPROVED`, sem divergências. |
| V3 | `octryx task show` dentro do sandbox | ✅ Saiu com a mensagem de M3 (`o sandbox do harness bloqueia o socket do Octryx; use as tools MCP…`). |
| V4 | Higiene | ✅ `shasum` de `~/.codex/config.toml`, `~/.claude/settings.json` e `~/.gemini/settings.json` iguais antes e depois; o modal de confiança da pasta temporária foi aceito pelo lead e não ficou gravado. Suíte completa: 303 testes, 0 falhas; `check-sensitive` limpo. |
| V5 | Pausa durante um turno longo (após A7), 2026-12-16 | ✅ Lead Codex 0.174.0 ocupado num turno de 4× `sleep 15`; `octryx pause` 9 s depois do início do turno. A instrução foi injetada 2 ms após o pedido, com a sessão ainda `busy` (sem passar pelo ocioso), e o Codex parou no meio do turno, gravou `.octryx/handoff.md` (registrando que o progresso não estava confirmado) e chamou `handoff_done`: **pausa em 6 s** (prazo 90 s), manifesto com o handoff. Retomada nativa com o briefing; `run.end` limpou a confiança da pasta e as configs globais ficaram idênticas. Suíte: 306 testes, 0 falhas. |

### Limitação que continua

Resolvida para Codex e Claude na TASK-A7: a instrução de pausa entra no turno em andamento (V5). Continua só para harnesses que não declaram entrada durante o turno (`agy`, `pty-generic`): neles a instrução espera o próximo ocioso, e um turno mais longo que `grace_seconds` ainda esgota o prazo. O trabalho não se perde (snapshot no checkpoint). Mitigação: aumentar `[pause] grace_seconds` (padrão 120).

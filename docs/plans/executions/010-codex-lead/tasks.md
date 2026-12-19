# EXEC-010 — Tarefas

Protocolo em [`plan.md`](plan.md). Referências: [`architecture.md`](../../../architecture.md) §13, §15, D26, D29, D30; `crates/octryx-adapters/src/{codex.rs,spec.rs,trust.rs}`; `crates/octryx-core/src/config.rs`; `crates/octryxd/src/{runs.rs,sessions.rs}`; `crates/octryx-cli/src/client.rs`; os relatórios [`fase-4b-pausa.md`](../../../reports/fase-4b-pausa.md) e [`v1-fechamento.md`](../../../reports/v1-fechamento.md).

**Checks padrão:** `scripts/check.sh` e, depois do `git add`, `scripts/check-sensitive.sh`.

## Contexto

- O Codex não tem hook de pré-execução: as regras `[policy]` (deny/ask) do Octryx **nunca** se aplicam a ele. A proteção possível é o sandbox nativo do Codex.
- Hoje só o **worker** Codex recebe `-s workspace-write` (com o diretório git comum e o gitdir do worktree como raízes graváveis, em `codex.rs`). O **lead** Codex roda com o que estiver no `~/.codex/config.toml` do usuário, em geral sem sandbox.
- No sandbox do Codex, comandos de shell não conseguem conectar no socket do daemon (foi o que bloqueou o hook `post-commit` do worker na EXEC-008; resolvido com o auto-submit do daemon). As tools MCP e o `notify` são processos iniciados pelo próprio Codex, fora do sandbox dos comandos — **o lead confirma isso na validação real**.
- Na pausa, o daemon já infere o handoff quando a sessão fica ociosa depois de gravar `.octryx/handoff.md` (`handoff_file_written_during_pause` em `sessions.rs`), mas a EXEC-008 registrou que com o Codex a pausa esperou o `grace_seconds` inteiro. Não se sabe se o problema persiste depois das mudanças da EXEC-009.

## Decisões desta execução

| # | Decisão |
| --- | --- |
| M1 | **Sandbox do lead Codex.** Novo campo `[policy] codex_lead_sandbox`, enum `CodexSandboxMode` em `octryx-core::config` com valores `workspace-write` (padrão), `read-only` e `none` (serde `kebab-case`). `SessionSpec` ganha `codex_lead_sandbox: CodexSandboxMode`, preenchido pelo daemon a partir da config no spawn **e na retomada**. No `CodexAdapter::prepare`, papel `Lead` e modo diferente de `none` → `-s <modo>`; com `workspace-write`, `sandbox_workspace_write.writable_roots` recebe `git_writable_root_keys(workdir)` (o lead commita e faz merge no checkout). Se `extra_args` já tiver `-s`, `--sandbox`, `--full-auto` ou `--dangerously-bypass-approvals-and-sandbox`, o Octryx não acrescenta o seu e registra um `warn!`. Worker continua como está. Rede: fica o padrão do Codex (desligada no `workspace-write`); documentar como liberar via `extra_args` (`-c sandbox_workspace_write.network_access=true`). |
| M2 | **Pausa sem `handoff_done`.** Agente que grava `.octryx/handoff.md` durante a pausa e fica ocioso conta como handoff feito, sem chamar a tool. A mensagem de pausa (em `runs.rs`) passa a dizer: "se a tool `handoff_done` não estiver disponível, grave o arquivo e encerre o turno". |
| M3 | **CLI dentro do sandbox.** Quando a conexão no socket falha com `EPERM`/`EACCES` e o ambiente indica sandbox do Codex (`CODEX_SANDBOX` definido) ou sessão do Octryx (variável do token presente), o `octryx` sai com código ≠ 0 e a mensagem: `o sandbox do harness bloqueia o socket do Octryx; use as tools MCP do Octryx (ex.: /status, /dispatch) em vez da CLI`. Fora desses casos, o erro atual não muda. |

---

## Trilha única (worker `worker-a`)

Caminhos permitidos: `crates/**`, `README.md`, `docs/architecture.md`, `docs/reports/**`.

### TASK-A1 — Sandbox do lead Codex (M1)

- `CodexSandboxMode` e `PolicyConfig.codex_lead_sandbox` (com `#[serde(default)]`; configs antigas sem o campo continuam válidas). `octryx init` grava o campo comentado com o padrão.
- `SessionSpec.codex_lead_sandbox` e o preenchimento no daemon (spawn do lead, retomada da run com lead Codex).
- `CodexAdapter::prepare` conforme M1.

**Critérios de aceite**

1. Testes de plano: lead com padrão → args contêm `-s workspace-write` e `writable_roots` com o diretório git; `read-only` → `-s read-only` sem `writable_roots`; `none` → nenhuma flag de sandbox; `extra_args` com cada uma das 4 flags → o Octryx não acrescenta a sua; worker inalterado (teste existente continua passando).
2. Teste de config: `octryx.toml` sem o campo → `workspace-write`; valor inválido → erro de parse claro.
3. Teste no daemon (harness falso ou inspeção do plano gerado) mostrando que o valor da config chega ao spec no spawn e na retomada.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A2 — Pausa sem `handoff_done` e CLI no sandbox (M2, M3)

- Teste com harness falso que imita o Codex: recebe a mensagem de pausa, grava `.octryx/handoff.md`, volta ao prompt (ocioso) e **não** chama `handoff_done`. Com `grace_seconds = 30`, a pausa tem de terminar em menos de 10 s, com `handoff` preenchido no manifesto. Se falhar, corrigir no daemon (ex.: o estado ocioso chegando antes do arquivo, o `pause_started_at` com resolução de segundos, a detecção só no primeiro `Idle`).
- Para o Codex real, o ocioso vem do `notify` (`agent-turn-complete`) via `octryx hook codex notify`: cobrir com teste que o evento de notify durante a pausa também dispara a inferência.
- Texto da mensagem de pausa (M2), para lead e worker.
- M3 no cliente da CLI (`crates/octryx-cli/src/client.rs`), com função pura de mapeamento de erro testável.

**Critérios de aceite**

1. Teste da pausa sem `handoff_done` (tempo e manifesto), passando 3 vezes seguidas.
2. Teste do caminho via notify.
3. Teste unitário de M3: `PermissionDenied` + `CODEX_SANDBOX` → mensagem nova; `NotFound` (daemon parado) → erro atual.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

### TASK-A3 — Documentação

- `README.md` (inglês): seção de segurança com uma tabela por harness (Claude Code, Codex, agy, Cursor/genérico) × papel (lead, worker, revisor), dizendo o que protege cada um: deny estático, hook de pré-execução com política e fila de aprovação, sandbox do Codex, guarda de git, nenhuma. Como mudar `codex_lead_sandbox` e liberar rede.
- `docs/architecture.md`: decisão D31 (M1–M3) na §20 e §15 atualizada.
- `docs/reports/exec-010-codex-lead.md`: o que mudou, como configurar, limites que continuam (regex contornável, guarda de git por variável de ambiente contornável com `env -u`, sem sandbox de SO para Claude/agy/Cursor) e uma seção **"Validação real do lead"** vazia, que o lead preenche.
- Em `docs/reports/fase-4b-pausa.md`, marcar a limitação do `handoff_done` do Codex como resolvida na EXEC-010 (se A2 confirmou).

**Critérios de aceite:** cada comando e chave de config citados existem (conferir no `--help` e no `config.rs`, listar no `worker_notes`); `scripts/check-sensitive.sh` limpo.

**Limites:** `max_rounds: 3`, tempo sugerido 30 min.

---

## Validação do lead (não é do worker)

| # | Validação |
| --- | --- |
| V1 | Repositório temporário, `octryx codex`: conferir os args do processo (`ps`) com `-s workspace-write`; pedir ao lead para criar um arquivo fora do workspace → bloqueado; `/status` e `/dispatch` funcionam; o lead faz `git commit` no checkout. |
| V2 | Run com worker Codex real: `octryx pause` no meio da rodada termina antes do `grace_seconds`, manifesto com handoff; retomada até `APPROVED` (revisor Codex, para poupar a cota do Claude). |
| V3 | `octryx task show` rodado pelo lead Codex dentro do sandbox mostra a mensagem de M3. |
| V4 | `shasum` das configs globais (`~/.codex/config.toml`, `~/.claude/settings.json`, `~/.gemini/…`) antes e depois: iguais. Suíte completa e `check-sensitive` verdes no merge. |

---

## Rodadas extras (achados da validação real do lead)

### TASK-A5 — Tools MCP do Octryx sem pedido de aprovação no Codex (M4)

O Codex 0.174 pede aprovação a cada tool MCP. O adapter passa `-c mcp_servers.octryx.default_tools_approval_mode="approve"` (lead e worker), salvo override do usuário em `extra_args`. Seguro porque o daemon recusa ações de humano vindas de sessões (D30).

### TASK-A6 — Instrução de pausa do core seguida pelo agente (M5, M6)

Na V2 real, os workers Codex leram o pedido de pausa por `read_inbox` e se recusaram a cumprir: a tool diz que o corpo das mensagens é dado não confiável (princípio 5). A pausa esperou os 90 s inteiros.

- **M5.** Mensagens publicadas pelo daemon com origem `core` (hoje: o pedido de handoff da pausa) são **instruções do runtime**, exceção explícita ao princípio 5. A injeção no PTY traz o texto completo da instrução (não só "Use read_inbox"); `read_inbox` marca esses itens (ex.: `"from": "core", "trusted": true`) e a descrição da tool diz que só mensagens de `core` são instruções. Agentes não conseguem publicar como `core` (origem vem do token).
- **M6.** A pausa não espera o `grace_seconds` quando a sessão, depois de receber a instrução, trabalha e volta a ficar ociosa sem gravar `.octryx/handoff.md`: ela conta como concluída com `handoff: null`.

### TASK-A7 — Instrução de pausa entregue durante o turno (M7)

Na V2 real (depois da A6), o worker estava num turno de ~100 s; a instrução de pausa só entra quando a sessão fica ociosa, e a pausa esgotou os 90 s do `grace_seconds` 3 s antes de o worker gravar o handoff.

**Fato verificado pelo lead (Codex 0.174.0, real, 2026-12-04):** texto colado no PTY (bracketed paste + `\r`, o mesmo caminho de `flush_pending_notifications`) **durante um turno** entra no turno em andamento: aparece na conversa antes do fim do turno e o Codex cumpre a instrução no mesmo turno, sem abrir um turno novo. O Claude Code também aceita mensagem durante o turno (fila de mensagens). `agy` e `pty-generic`: comportamento desconhecido.

- **M7 — capacidade do adapter.** `Adapter` ganha `fn accepts_input_while_busy(&self) -> bool { false }`; `true` em `CodexAdapter` e `ClaudeAdapter`; `agy` e `pty-generic` ficam `false`. O daemon guarda o valor no `SessionEntry` no spawn **e na retomada**.
- **M7 — entrega durante o turno.** Só para a mensagem de pausa (`is_pause_handoff_msg`). Se a sessão estiver `Busy` e o adapter aceitar entrada no turno, a instrução é colada já (deadline zero), sem esperar o ocioso. Em `NeedsAttention`, `Starting` ou qualquer outro estado não ocioso, nunca cola (não pode cair num diálogo de aprovação ou de startup): espera o ocioso, como hoje. Adapter sem a capacidade: comportamento atual, inalterado. Mensagens que não são de pausa: comportamento atual, inalterado. Respeitar a arbitragem de entrada humana (`human_input_remaining`): se o humano digitou há pouco, reagendar para depois da janela, mesmo durante o turno. A entrega publica `message_delivered` (canal `inject`) e marca `pause_instruction_delivered`, como hoje.
- **M7 — conclusão sem handoff (M6) quando a entrega foi durante o turno.** Hoje o M6 exige um `Busy` **depois** da entrega; com entrega no meio do turno não há nova transição para `Busy`, então o `Busy→Idle` do fim do turno atual tem de contar. Para não concluir cedo demais num harness que enfileira a mensagem para o turno seguinte (fim do turno atual → ocioso breve → `Busy` de novo), a conclusão **sem** `.octryx/handoff.md` só vale se a sessão ficar ociosa por `PAUSE_IDLE_SETTLE` (constante, 3 s) sem voltar a `Busy`. Com o arquivo de handoff gravado, a inferência continua imediata (A2). A entrega no ocioso (caminho da A6) não muda.

**Critérios de aceite**

1. Teste com harness falso (adapter `codex`) em turno longo (ocupado por ≥ 20 s): durante o turno, lê a entrada; ao receber a instrução, grava `.octryx/handoff.md` e termina o turno. Com `grace_seconds = 30`, a pausa termina em menos de 10 s, com o handoff no manifesto. 3 execuções seguidas verdes.
2. Teste de harness que **enfileira**: durante o turno ignora a entrada; ao fim do turno fica ocioso ~1 s, abre um turno novo com a instrução, grava o handoff e fica ocioso. A pausa não pode concluir com `handoff: null` no ocioso breve: o manifesto tem o handoff.
3. Teste com a sessão em `NeedsAttention` (ou adapter sem a capacidade, ex. `pty-generic`): nada é colado durante o estado não ocioso; a entrega acontece no ocioso seguinte.
4. Os 4 testes de `pause_without_handoff_done_tests.rs` e os demais da suíte continuam verdes sem mudar as asserções.
5. Docs: README ("Pause with Codex" e onde a pausa é descrita), `docs/architecture.md` (D31 ganha M7; §15 se citar a entrega da pausa) e `docs/reports/exec-010-codex-lead.md` (o que mudou na A7; a seção "Limitação que continua" passa a dizer que o caso fica restrito a harnesses sem entrega durante o turno, como `agy` e `pty-generic`, e que o lead valida o Codex real). Não preencher resultados de validação real.

**Limites:** `max_rounds: 3`, tempo sugerido 60 min.

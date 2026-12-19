# EXEC-004 — Fase 2, parte B: integração

> Segunda execução paralela e a primeira em que **o lead sobe e supervisiona os workers sozinho**, em modo não interativo, como o `octryxd` vai fazer. O humano autorizou auto-aprovação total (`--dangerously-skip-permissions` no `agy`, `--yolo` no Cursor Agent): é uma **exceção consciente** à regra da §15 (auto-aprovação só em sandbox), compensada por worktree por agente, regras do prompt e supervisão do lead, que pode encerrar os processos.

| Campo | Valor |
| --- | --- |
| Execução | `EXEC-004` |
| Fase do roadmap | [Fase 2 — Sessões visíveis](../../../architecture.md#fase-2--sessões-visíveis), parte B: daemon gerenciando sessões, CLI, `attach`, launcher `octryx <perfil>` com `Ctrl-]`, registro de sessões (D25) |
| Lead | Claude Code, checkout principal, branch `exec/004-fase-2b`. Sobe os workers, acompanha os logs, revisa e faz os merges |
| Worker `agy-a` | Antigravity (`gemini-4-hydrogen-high`), **Trilha A (daemon)**, worktree `../octryx-wt-a`, branch `exec/004-a` |
| Worker `grok-b` | Cursor Agent (`cursor-grok-4.6-high`), **Trilha B (CLI e adapters)**, worktree `../octryx-wt-b`, branch `exec/004-b` |
| Estado único | `status.yml` no checkout principal (caminho absoluto no prompt) |
| Tarefas | [`tasks.md`](tasks.md) |

## Objetivo

Fechar a Fase 2: o Octryx passa a **subir agentes de verdade**. O daemon cria e supervisiona sessões PTY com os adapters, publica o estado no bus e registra cada sessão; a CLI dá `attach`, repassa hooks e oferece o launcher `octryx claude` com troca de sessão por `Ctrl-]`.

**Critério de saída da Fase 2** ([arquitetura](../../../architecture.md#fase-2--sessões-visíveis)): `claude --octryx` abre o Claude com aparência normal; três sessões de harnesses diferentes visíveis pela troca com `Ctrl-]` e por `attach`; estado `Idle` / `Busy` / `NeedsAttention` detectado corretamente em cenário roteirizado; sessão encerrada sem processos órfãos.

## Preparação feita pelo lead

Commit na `exec/004-fase-2b`:

- **`octryx-core::api`**: o contrato entre daemon e CLI. Métodos (`session.spawn`, `session.list`, `session.get`, `session.kill`, `session.attach`, `hook.report`), parâmetros e resultados, códigos de erro, payloads dos eventos `agents.*` (D25) e o protocolo binário do `attach` (`AttachFrame`, com testes). **Não altere este arquivo**; se ele não servir, abra uma pergunta.
- Dependências novas já travadas no `Cargo.lock`: `octryxd` → `octryx-pty`, `octryx-adapters`, `uuid`; `octryx-cli` → `nix`, `chrono`.

## Modo de execução dos workers

- O lead sobe cada worker em **modo não interativo** (`agy -p …`, `agent -p …`), em segundo plano, no worktree dele, com a saída em `stream-json` gravada num log fora do repositório.
- Não há humano para responder no terminal. Dúvida bloqueante: registre em `questions`, mova a tarefa para `BLOCKED` e siga para outra elegível. Sem nada elegível, preencha o handoff e **termine a sessão**: o lead responde e sobe o worker de novo.
- Toda a comunicação com o lead passa pelo `status.yml`.

## Protocolo

O mesmo da [EXEC-003](../003-fase-2a-paralelo/plan.md#protocolo-paralelo): worktree e branch próprios, estado único editado pelo caminho absoluto e **nunca commitado por workers**, edição só no bloco da própria tarefa, `questions` e `events` só com acréscimos no fim, reivindicação do pool com releitura após 5 s, entrega com `scripts/check.sh` → `git add` só dos caminhos → `scripts/check-sensitive.sh` → commit → atualização do `status.yml`. Datas reais via `date`. Sem dependências novas, sem mexer em `Cargo.toml` da raiz nem no `Cargo.lock`.

Ajustes desta execução:

- Commits `TASK-<id>: <título>`.
- **Deduplicação de estado** (aprendizado da EXEC-003): "mudança de estado" significa estado diferente do anterior. Repetir o mesmo estado com outro detalhe não é mudança.
- **Testes com harness real** continuam `#[ignore]`. Testes automáticos usam harnesses falsos: cada trilha cria o seu nos próprios testes (a Trilha B entrega também o `crates/octryx-cli/tests/fixtures/fake_harness.py`, usado na ponta a ponta).

## Regras de segurança

As da EXEC-003, mais:

- Você roda com auto-aprovação total. **Nenhum comando fora do seu worktree**, exceto: ler os arquivos do checkout principal citados no prompt, editar o `status.yml` compartilhado, usar `/tmp` para dados temporários de teste e rodar os harnesses (`claude`, `codex`, `agy`, `agent`) em testes.
- Nunca altere configurações globais (`~/.claude/`, `~/.codex/`, `~/.gemini/`, `~/.cursor/`, `~/.config/`, `~/.cargo/`, shell rc). Nunca instale nada globalmente.
- Nunca rode harnesses de teste com auto-aprovação total. Prompts de teste mínimos.
- Nenhum `git push`, `merge`, `rebase`, `reset --hard`, `clean -fd` ou alteração em outra branch.
- Encerre todo processo que iniciar, inclusive daemons `octryxd` de teste (sempre com `--data-dir` temporário e curto, por causa do limite do socket).

# EXEC-017 — Correção do daemon, segurança e limpeza

## Objetivo

Parar o loop de CPU do daemon da v0.1.0 e fechar as lacunas de segurança e de disco.

**Ponto de partida (2026-12-21):** `main` em `c08eac3`. Sem sessão ativa, o daemon usa cerca de 105% de CPU quando há entregas vencidas no banco. `cargo audit` acusa 4 vulnerabilidades.

## Etapas

1. **Daemon:** loop do agendador (T1), entregas de sessões encerradas (T2), dependências (T3).
2. **Repositório e CI:** auditoria no CI (T5) e cadeia de release (T6). A proteção da `main` e o Dependabot (T7) já foram ligados em 2026-12-21.
3. **Sandbox dos agentes:** leituras negadas (T8) e rede dos checks (T9).
4. **Operação:** `octryx clean` (T10), `octryx doctor` (T11) e fechamento (T12). Fica para depois do primeiro PR.

As etapas 1 a 3 saem num PR único. Cada etapa é validada antes de começar a seguinte. O release (T4) vem depois do merge.

## Fora do escopo

Adapter do Cursor, harnesses reais no Linux e app desktop.

## Protocolo

- Worker: Antigravity CLI (`agy`), modelo Gemini Helium, effort high, uma tarefa por rodada no worktree `../octryx-wt-017`, sem commitar.
- O lead revisa o diff, roda as suítes de macOS e Linux, commita e manda seguir.
- Antes do PR: `scripts/check.sh`, `scripts/linux/check.sh` e `scripts/check-sensitive.sh`.

## Regras de segurança

As da EXEC-016 valem inteiras: sem configurações globais, sem instalar nada, sem harness real no worker, sem push/merge/rebase/reset, `[notify] command = []` nos testes, negação só provada em pastas temporárias, e três falhas iguais param a tarefa. Mais:

- O daemon em uso e o banco dele não são parados nem alterados sem autorização do dono da máquina.

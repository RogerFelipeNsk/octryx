# EXEC-015 — Linux: suíte portável e sandbox Landlock nos workers

> Deixa o Octryx pronto para Linux: a suíte roda num container Linux (`scripts/linux/check.sh`) e workers, checks e revisor oneshot ganham sandbox de SO com Landlock, no mesmo lugar onde o macOS usa Seatbelt. Decisão do usuário (2026-12-19): Landlock, nativo do kernel e sem dependência externa, no lugar do bubblewrap.

## Objetivo

1. `scripts/linux/check.sh` verde (fmt, clippy, testes) num container Debian com Rust 1.100. ✅ L1 (`a6dc5ac`).
2. `worker_sandbox = "auto"` liga o Landlock no Linux quando o kernel tem ABI ≥ 2; `"os"` recusa subir sem ele; `"none"` desliga. A sessão reporta `linux-landlock`.
3. O lançador `octryx-sandbox` aplica as regras e faz `exec` do programa; o daemon embrulha worker, checks e revisor nele, como faz com `sandbox-exec` no macOS.
4. Documentação: suporte por plataforma, limites do Landlock frente ao Seatbelt, D37.

## Fora do escopo

- Windows (ConPTY).
- Restringir rede, CPU ou processos. O Landlock da EXEC-015 cobre só o sistema de arquivos, como o Seatbelt.
- Harnesses reais no Linux: não há login deles no container. A validação é com harness falso e git real.

## Protocolo

- O worker Codex (`gpt-6-luna`, `codex exec`) faz uma tarefa por rodada no worktree `../octryx-wt-015`, branch `exec/015-a`. Não commita.
- O lead roda `scripts/check.sh` (macOS) e `scripts/linux/check.sh` (Linux) fora do sandbox, revisa, commita uma vez por tarefa e manda seguir.
- O worker não alcança o Docker; para o Linux ele usa `cargo clippy --workspace --all-targets --target aarch64-unknown-linux-gnu -- -D warnings`, que compila os testes `cfg(target_os = "linux")` sem rodá-los.

## Regras de segurança

As da EXEC-014 valem inteiras (sem configs globais, sem instalar nada, sem harness real, sem push/merge/rebase/reset, `[notify] command = []`, 3 falhas iguais e para). Mais:

- A negação de escrita e de leitura só é provada em pastas temporárias criadas pelo teste, nunca no `HOME` real.
- Teste de sandbox não pode se desligar ao detectar ambiente: no Linux, Landlock ausente é falha, não `skip`.
- O lançador falha fechado: regra inválida, ABI < 2 ou ruleset não aplicado saem com erro, sem rodar o programa.
- A única dependência nova é `landlock` (já adicionada pelo lead), só no alvo Linux do `octryxd`.

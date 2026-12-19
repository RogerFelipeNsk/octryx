# `octryx-pty`

Gerenciamento de sessões PTY, emulação de terminal (`vt100`), extração incremental de sequências OSC, resposta automática a `CSI 6 n`, ring buffer, múltiplos assinantes (`attach`) e `SessionManager` para o Octryx.

## Componentes principais

- `PtySession` / `SpawnSpec`: spawn em PTY com ambiente explícito (`env_clear` + lista fornecida), `cwd` obrigatório, sessão e grupo de processos próprios (`setsid` + `nix::sys::signal::killpg` sem `unsafe`), `write`, `paste` (*bracketed paste* + `\r` opcional), `resize`, `wait`, `terminate` e `Drop` sem órfãos.
- `TerminalEmulator` / `ScreenSnapshot`: emulador `vt100` implementando `octryx_core::ScreenView` e geração de `redraw_bytes()` para restaurar a tela em um terminal limpo.
- `OscExtractor` / `Csi6nDetector`: extratores incrementais sobre o fluxo bruto (incluindo sequências quebradas entre leituras). `CSI 6 n` responde `ESC [ <linha> ; <coluna> R` (base 1) automaticamente quando não há cliente conectado via `attach`.
- `AttachHandle`: assinante conectado com bytes de redesenho inicial atômicos, fluxo ao vivo e política de tamanho por foco (`focus()`).
- `SessionManager` / `SessionObserver`: registro concorrente `SessionId -> PtySession` com hooks `on_spawn`, `on_output`, `on_osc`, `on_exit`, `kill`, `kill_all` e `Drop` limpando todas as sessões.

## Testes automatizados

```bash
cargo test -p octryx-pty
```

Todos os testes padrão usam processos locais (`sh`, `python3`) sem dependência de rede nem de harnesses instalados.

## Teste com harness real (`#[ignore]`, critério X1)

O teste `real_harness_claude_starts_with_minimal_env_and_exits_cleanly` em `tests/manager_attach_tests.rs` sobe o `claude` real com `--tools ""` em uma `PtySession` usando apenas um ambiente explícito mínimo (`TERM`, `PATH`, `HOME`, `USER`), aguarda o prompt interativo via `ScreenView`, confirma `Claude Code` e `❯` na tela e encerra o grupo de processos verificando ausência de órfãos via `pgrep -g <pgid>`.

Como executar (requer `claude` instalado e autenticado localmente):

```bash
cargo test -p octryx-pty real_harness_claude_starts_with_minimal_env_and_exits_cleanly -- --ignored --nocapture
```

### Resultado registrado (X1)

- **Data:** 2026-11-20
- **Comando:** `cargo test -p octryx-pty real_harness_claude_starts_with_minimal_env_and_exits_cleanly -- --ignored --nocapture`
- **Ambiente explícito passado à `PtySession`:** apenas `TERM=xterm-256color`, `PATH`, `HOME` e `USER` (sem herdar o restante do ambiente do processo pai).
- **Args:** `--tools ""` em PTY `100x30`.
- **Observado:** `claude` subiu na sessão PTY, exibiu o banner `Claude Code` e o prompt `❯` confirmados via `ScreenView::text()`, e foi encerrado com `terminate(500ms)` sem deixar processos órfãos (`pgrep -g <pgid>` vazio) em `1.60s` (`1 passed; 0 failed`). Nenhum dado de conta ou configuração global foi alterado.

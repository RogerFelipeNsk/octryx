# mini-mux — Spike de multiplexação de PTYs (TASK-007)

Binário `spikes/pty-lab/src/bin/mini-mux.rs`, reutilizando `PtySession`, `vt100` e `PrefixStateMachine` (`spikes/pty-lab/src/mux.rs`).

## Uso

```bash
cd spikes/pty-lab
cargo run --bin mini-mux -- [--prefix C-o] -- <comando1> [args...] ::: <comando2> [args...] [::: ...]
```

Com base nos resultados da Fase 0 (`C15`), recomenda-se usar `--prefix C-]` quando algum harness controlado for `claude`, `codex` ou `agy`, pois todos atribuem função nativa a `Ctrl-o`.

### Atalhos

| Tecla | Ação |
| --- | --- |
| `<prefix> 1`…`9` | Torna a sessão N visível (e sincroniza seu tamanho com o terminal atual) |
| `<prefix> l` | Desenha overlay centralizado com a lista de sessões (`rodando` / `encerrada`) |
| `<prefix> q` | Encerra todas as sessões (inclusive seus grupos de processos) e sai |
| `<prefix> <prefix>` | Envia o byte literal da tecla de prefixo para a sessão visível |

---

## Teste real com dois harnesses simultâneos (`claude` + `codex`)

### Como reproduzir

O teste foi executado de forma automatizada e determinística com o próprio `pty-probe` conduzindo o `mini-mux --prefix C-]` sobre **`claude 2.1.329`** (sessão 1) e **`codex 0.169.0`** (sessão 2) simultâneos (usando `CODEX_HOME` temporário em `/tmp` com symlink read-only de `auth.json` para não alterar `~/.codex/`):

```bash
cd spikes/pty-lab && cargo build --bins
cd ../..

REAL_CWD=$(python3 -c 'import os; print(os.path.realpath("."))')
TMP_HOME=$(mktemp -d /tmp/octryx-mux-codex.XXXXXX)
trap "rm -rf '$TMP_HOME'" EXIT
ln -s ~/.codex/auth.json "$TMP_HOME/auth.json"
cat > "$TMP_HOME/config.toml" <<EOF
check_for_update_on_startup = false
[projects."$REAL_CWD"]
trust_level = "trusted"
EOF

CODEX_HOME="$TMP_HOME" ./spikes/pty-lab/target/debug/pty-probe run --cols 120 --rows 40 \
  --out spikes/pty-lab/out/mini-mux-harnesses \
  --script spikes/pty-lab/scripts/mini-mux-two-harnesses.probe \
  -- ./spikes/pty-lab/target/debug/mini-mux --prefix C-] \
  -- claude --tools "" ::: codex --no-daemon -a on-request -s read-only
```

Roteiro executado (`43` passos, `exit_code=0`):
1. Aguarda sessão 1 (`claude`) ficar ociosa em `120x40`.
2. Abre overlay com `C-] l` (`02_overlay_list.txt`).
3. Alterna direto do overlay para sessão 2 (`codex`) com `2` (`03_switched_session2_codex_120x40.txt`).
4. Envia prompt `responda apenas MUX_CODEX_OK` pelo passthrough e valida resposta `• MUX_CODEX_OK`.
5. Redimensiona o terminal real para `80x24` na sessão 2 (`04_codex_resized_80x24.txt`).
6. Volta para sessão 1 (`claude`) com `C-] 1` já no tamanho `80x24` (`05_switched_back_claude_80x24.txt`).
7. Redimensiona para `120x40`, testa `C-] C-]` e envia `responda apenas MUX_CLAUDE_OK`, validando `⏺ MUX_CLAUDE_OK` (`06_claude_after_prompt_120x40.txt`).
8. Encerra com `C-] q` e verifica ausência de processos órfãos (`pgrep` vazio).

---

## Observações técnicas

### O que funcionou

- **Passthrough em modo raw (`cfmakeraw`):** toda entrada normal chegou intacta às sessões 1 e 2; apenas a sequência de prefixo foi interceptada por `PrefixStateMachine`.
- **Troca instantânea sem esperar repintura:** ao enviar `C-] 2` e `C-] 1`, a tela da sessão destino apareceu completa imediatamente a partir de `vt100::Screen::state_formatted()`.
- **Sessões em segundo plano ativas:** enquanto `codex` estava em segundo plano no início e enquanto `claude` ficou em segundo plano durante o turno do `codex`, ambas as threads leitoras continuaram consumindo o PTY e atualizando seus emuladores `vt100`.
- **Overlay `<prefix> l`:** desenhou sobre a tela do Claude Code mostrando os dois processos (`rodando`), alternou com `2` e também restaura a tela da sessão ativa ao fechar com `Esc`/`l`.
- **Restauração e limpeza:** ao sair com `C-] q`, `RawTerminalGuard::drop` restaurou `termios`, desabilitou modos de mouse/paste/alternate screen e `PtySession::terminate` encerrou ambos os grupos de processos sem órfãos.

### Glitches de redesenho e pontos de atenção

1. **Vazamento de modos de entrada (mouse/bracketed paste) entre sessões:**
   - Tanto `claude` quanto `codex` habilitam mouse tracking (`\x1b[?1000h`, `\x1b[?1002h`, `\x1b[?1006h`) e bracketed paste (`\x1b[?2004h`).
   - Se a troca de sessão apenas limpasse a tela (`\x1b[2J\x1b[H`), modos ligados pela sessão anterior poderiam vazar para a nova. O `mini-mux` evita isso emitindo `\x1b[0m\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[2J\x1b[H` antes de `state_formatted()`, que re-emite apenas os modos ativos da sessão destino.
2. **Query `CSI 6 n` (`\x1b[6n`) em sessão de fundo (Codex):**
   - Na `TASK-004`, observamos que o Codex envia `\x1b[6n` no startup/resize e aguarda ~2s se ninguém responder. No `mini-mux`, quando uma sessão **não visível** emite `\x1b[6n`, o mux responde automaticamente `\x1b[<row+1>;<col+1>R` usando `session.cursor_position()` do `vt100`, evitando travamentos de 2s em segundo plano.
3. **Glitch residual em overlay ao vivo:**
   - Enquanto `OverlayList` está aberto, bytes de `PtyOutput` da sessão ativa são retidos do `stdout` (mas continuam atualizando `vt100`) para que o programa não sobrescreva o overlay; ao fechar o overlay, a tela inteira é redesenhada do `vt100`, garantindo consistência sem perda de saída.

### Cores, alternate screen, cursor e resize

- **Cores:** `raw.log` registrou 25 sequências 24-bit truecolor (`\x1b[38;2;...`) e cores 256-palette (`\x1b[38;5;...`) preservadas tanto no passthrough quanto na repintura via `vt100::Screen::state_formatted()`.
- **Alternate screen:** `mini-mux` entra em alternate screen (`\x1b[?1049h`) ao iniciar e sai (`\x1b[?1049l`) no `Drop` do `RawTerminalGuard`, preservando o scrollback original do terminal do usuário. Como `state_formatted()` renderiza a grade ativa do `vt100` (principal ou alternada), a troca entre Claude Code e Codex mantém ambas isoladas sem misturar buffers. (Nota: quando uma sessão interna emite `\x1b[?1049l` ao encerrar, pode fechar o alternate screen do terminal externo se estiver visível; no `octryx-pty` da Fase 2 vale filtrar `\x1b[?1049h`/`l` do stream passthrough, mantendo o alternate screen sob controle exclusivo do mux.)
- **Cursor:** `state_formatted()` re-emite visibilidade (`\x1b[?25h` / `\x1b[?25l`) e posição exata do cursor após o redesenho. No `raw.log`, foram observadas 103 ocorrências de `\x1b[?25h` e 53 de `\x1b[?25l`.
- **Resize:** `SIGWINCH` atualiza `(cols, rows)` via `TIOCGWINSZ` e redimensiona a sessão ativa. Ao alternar com `<prefix> N`, o `mini-mux` compara `session.screen_size()` com `(cols, rows)` atuais e aplica `resize` antes do redesenho — validado na transição `04_codex_resized_80x24` → `05_switched_back_claude_80x24`, onde o Claude Code reajustou imediatamente suas barras de `120` para `80` colunas.

### Capturas de tela (texto) do teste real

#### Overlay `<prefix> l` sobre Claude Code (`120x40`)

```text
                                 +---------------------------------------------------+
                                 | Octryx mini-mux  (prefixo: C-])                   |
                                 |                                                   |
                                 | * [1] claude --tools                rodando       |
                                 |   [2] codex --no-daemon -a on-req…  rodando       |
                                 |                                                   |
                                 | [1-9] alternar  [l/Esc] fechar  [q] encerrar tudo |
                                 +---------------------------------------------------+
```

#### Sessão 2 (`codex`) após troca e resize para `80x24`

```text
  >_ OpenAI Codex (v0.169.0)
     ~/Projects/RogerFelipe/Octryx


› responda apenas MUX_CODEX_OK


• MUX_CODEX_OK

  Worked for 1s • 01:44
...
› Ask Codex to do anything

  GPT-6.2-Sol default · ~/Projects/RogerFelipe/Octryx · Responder MUX_CODEX_OK
  ← for agents · ? for shortcuts
```

#### Volta para Sessão 1 (`claude`) já sincronizada em `80x24`

```text
 ▐▛███▛█   Claude Code v2.1.329
▝▜██████▀  Opus 5.5 with high effort · Claude Pro
 ▝▝   ▝▝   ~/Projects/RogerFelipe/Octryx
...
                                                              ● high · /effort
────────────────────────────────────────────────────────────────────────────────
❯ Try "create a util logging.py that…"
────────────────────────────────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents
```

#### Sessão 1 (`claude`) após `resize 120 40`, `C-] C-]` e prompt

```text
 ▐▛███▛█   Claude Code v2.1.329
▝▜██████▀  Opus 5.5 with high effort · Claude Pro
 ▝▝   ▝▝   ~/Projects/RogerFelipe/Octryx


❯ responda apenas MUX_CLAUDE_OK

⏺ MUX_CLAUDE_OK

✻ Cogitated for 3s · done 1:44 AM
...
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)
```

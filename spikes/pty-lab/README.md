# pty-lab

Ferramenta de laboratório em Rust para abrir comandos em um PTY, manter o estado da tela via emulador de terminal (`vt100`), injetar texto/teclas e executar roteiros automatizados.

## Dependências escolhidas

- `portable-pty` (`0.9`): criação de PTY e spawn de processos em sessão/grupo próprios.
- `vt100` (`0.18`): emulação de terminal VT100/ANSI em memória para snapshots e `wait_text`.
- `regex`, `serde`/`serde_json`, `clap`, `libc`.

## Uso

```bash
cd spikes/pty-lab
cargo run --bin pty-probe -- run \
  --cols 120 --rows 40 \
  --script scripts/sh-greeting.probe \
  -- sh -c 'printf "nome? "; read n; echo "ola $n"'
```

Opções:
- `--cols <N>`: colunas iniciais do PTY (padrão `120`)
- `--rows <N>`: linhas iniciais do PTY (padrão `40`)
- `--out <dir>`: diretório de saída (padrão `spikes/pty-lab/out/<timestamp>/`)
- `--script <arquivo>`: arquivo de roteiro; se omitido, aguarda o encerramento do processo

Saídas geradas em `--out`:
- `raw.log`: bytes brutos recebidos do PTY
- `timeline.jsonl`: eventos JSON por linha (`output`, `idle`, `step`, `exit`, `error`)
- `<nome>.txt`: snapshots de tela em texto puro

## Formato do roteiro

Um passo por linha; linhas vazias e iniciadas por `#` são ignoradas (comentários inline `#` após argumentos também são aceitos).

| Passo | Descrição |
| --- | --- |
| `sleep <ms>` | Aguarda `<ms>` milissegundos |
| `wait_idle <ms> [timeout_ms]` | Aguarda ficar `<ms>` sem saída do PTY (timeout padrão `max(10000, ms*10)`) |
| `wait_text <regex> [timeout_ms]` | Aguarda `<regex>` aparecer na tela atual do `vt100` |
| `send <texto>` | Envia texto ao PTY (use aspas para espaços; suporta `\n`, `\t`, `\\`, `\"`, `\r`) |
| `paste <texto>` | Envia texto envolvido em *bracketed paste* (`ESC[200~ ... ESC[201~`) |
| `key <tecla>` | Envia tecla: `Enter`, `Esc`, `Tab`, `Backspace`, `Up`, `Down`, `Left`, `Right`, `C-a`…`C-z`, `C-]`, `C-\` |
| `snapshot <nome>` | Grava a tela atual em `<out>/<nome>.txt` |
| `resize <cols> <rows>` | Redimensiona o PTY e o emulador `vt100` |
| `expect_exit [timeout_ms]` | Aguarda o processo terminar e registra o exit code |

## Verificação

```bash
cd spikes/pty-lab
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

# Probes — Claude Code (`claude`)

Probes reproduzíveis da TASK-003 em `spikes/harness-probes/claude-code/`.
Saídas temporárias vão para `out/` (ignorado pelo git); snapshots de referência ficam em `evidence/`.

## Pré-requisitos

Build do `pty-probe`:

```bash
cd spikes/pty-lab && cargo build --bin pty-probe
```

Execute os comandos abaixo a partir da raiz do repositório. Nenhuma configuração global em `~/.claude/` é modificada.

## 1. Probes não interativos (C01, C02, C03, C04, C05, C06, C07, C09, C16, C17)

```bash
mkdir -p spikes/harness-probes/claude-code/out

# C01 / C08 / C18: oneshot JSON
claude -p --output-format json --tools "" -- "responda apenas OK"

# C02 / C04 / C05 / C06 / C17: stream-json + hooks por sessão + MCP estrito + token no ambiente
OCTRYX_PROBE_TOKEN="probe-token-claude-123" claude -p \
  --output-format stream-json --verbose --include-hook-events \
  --settings spikes/harness-probes/claude-code/settings-hooks.json \
  --mcp-config spikes/harness-probes/claude-code/mcp-config.json \
  --strict-mcp-config \
  --allowedTools "mcp__octryx-probe__octryx_probe_ping" \
  -- "chame a tool octryx_probe_ping e responda apenas OK"

# C03: entrada contínua via stream-json
printf '{"type":"user","message":{"role":"user","content":"responda apenas S1"}}\n{"type":"user","message":{"role":"user","content":"responda apenas S2"}}\n' \
  | claude -p --input-format stream-json --output-format stream-json --verbose --tools ""

# C07: slash command por sessão via --plugin-dir
claude -p --plugin-dir spikes/harness-probes/claude-code/test-plugin \
  --output-format json --tools "" -- "/octryx-probe-plugin:octryx-ping"

# C16: modos restritos de revisor
claude -p --permission-mode plan --tools "Read,Grep,Glob" --output-format json -- "responda apenas PLAN_OK"
claude -p --restricted --output-format json -- "responda apenas RESTRICTED_OK"
```

## 2. Probes interativos com `pty-probe` (C06 permissão, C11, C12, C13, C14, C15)

> Nota: na versão inicial do `pty-probe` (`TASK-002`), `portable-pty` inicia no `$HOME` quando `cwd` não é explicitado; por isso usamos `sh -c "cd '$PWD' && exec claude ..."` para garantir o diretório do repositório.

```bash
# C06 (PermissionRequest), C12 (80x24/120x40/resize), C13 (paste multilinha), C14 (diálogo), C15 (C-o / C-] / C-\)
sed 's|hooks.jsonl|hooks_pty.jsonl|g' spikes/harness-probes/claude-code/settings-hooks.json \
  > spikes/harness-probes/claude-code/out/settings-pty.json

./spikes/pty-lab/target/debug/pty-probe run --cols 120 --rows 40 \
  --out spikes/harness-probes/claude-code/out/pty \
  --script spikes/harness-probes/claude-code/probe-pty.probe \
  -- sh -c "cd '$PWD' && exec claude --settings '$PWD/spikes/harness-probes/claude-code/out/settings-pty.json' --permission-mode manual --tools Bash"

# C11: envio de prompt durante o turno (fila)
./spikes/pty-lab/target/debug/pty-probe run --cols 120 --rows 40 \
  --out spikes/harness-probes/claude-code/out/queue \
  --script spikes/harness-probes/claude-code/probe-queue.probe \
  -- sh -c "cd '$PWD' && exec claude --tools ''"
```

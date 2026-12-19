# Probes — Antigravity CLI (`agy`)

Probes reproduzíveis da TASK-005 em `spikes/harness-probes/antigravity/`.
Saídas temporárias vão para `out/` (ignorado pelo git); snapshots de referência ficam em `evidence/`.

## Pré-requisitos

Build do `pty-probe`:

```bash
cd spikes/pty-lab && cargo build --bin pty-probe
```

Execute sempre a partir da raiz do repositório. Todas as sessões de teste são processos separados da sessão ativa. Nenhuma configuração global em `~/.gemini/` é modificada.

## 1. Probes não interativos e ACP (C01–C09, C16–C18)

```bash
mkdir -p spikes/harness-probes/antigravity/out

# C01 / C08 / C18: oneshot JSON
agy -p "responda apenas OK" --output-format json

# C02: stream-json
agy -p "responda apenas OK" --output-format stream-json

# C03 (stream-json): entrada contínua em NDJSON (2 turnos na mesma conversa)
printf '{"event":"user","message":{"role":"user","content":"responda apenas S1"}}\n{"event":"user","message":{"role":"user","content":"responda apenas S2"}}\n' \
  | agy -p "" --input-format stream-json --output-format stream-json

# C03 / C04 / C17 (ACP): initialize, session/new com mcpServers, session/prompt e session/request_permission
python3 spikes/harness-probes/antigravity/probe-acp.py

# C04 / C05 / C06 / C07 / C17 (workspace .agents isolado em /tmp)
bash spikes/harness-probes/antigravity/probe-workspace-hooks.sh

# C09: retomada por ID
agy -p "responda apenas RESUME_OK" --conversation <CONVERSATION_ID> --output-format json

# C16: modo somente planejamento
agy -p "responda apenas PLAN_OK" --mode plan --output-format json
```

## 2. Probes interativos no PTY (C11–C15)

```bash
# C12, C13, C14, C15
./spikes/pty-lab/target/debug/pty-probe run --cols 120 --rows 40 \
  --out spikes/harness-probes/antigravity/out/pty \
  --script spikes/harness-probes/antigravity/probe-pty.probe \
  -- sh -c "cd '$PWD' && exec agy --mode accept-edits"

# C11: envio de prompt durante o turno (fila)
./spikes/pty-lab/target/debug/pty-probe run --cols 120 --rows 40 \
  --out spikes/harness-probes/antigravity/out/queue \
  --script spikes/harness-probes/antigravity/probe-queue.probe \
  -- sh -c "cd '$PWD' && exec agy --mode plan"
```

# Probes — Codex CLI (`codex`)

Probes reproduzíveis da TASK-004 em `spikes/harness-probes/codex/`.
Saídas temporárias vão para `out/` (ignorado pelo git); snapshots de referência ficam em `evidence/`.

## Pré-requisitos

Build do `pty-probe`:

```bash
cd spikes/pty-lab && cargo build --bin pty-probe
```

Execute os comandos abaixo a partir da raiz do repositório. Nenhuma configuração global em `~/.codex/` é modificada.

## 1. Probes não interativos e `app-server` (C01–C04, C06, C08–C11, C16–C18)

```bash
mkdir -p spikes/harness-probes/codex/out/app-server-schema

# C03: gerar JSON Schemas do codex app-server
codex app-server generate-json-schema --out spikes/harness-probes/codex/out/app-server-schema

# C01 / C02 / C04 / C06 (notify) / C17 (env_vars): exec com overrides via -c
OCTRYX_PROBE_TOKEN="probe-token-codex-123" codex exec --json -s read-only \
  -c 'notify=["python3","spikes/harness-probes/common/hook_recorder.py","notify","spikes/harness-probes/codex/out/notify.jsonl"]' \
  -c 'mcp_servers.octryx-probe.command="python3"' \
  -c 'mcp_servers.octryx-probe.args=["spikes/harness-probes/common/test_mcp_server.py","spikes/harness-probes/codex/out/mcp_env.jsonl"]' \
  -c 'mcp_servers.octryx-probe.env_vars=["OCTRYX_PROBE_TOKEN"]' \
  -c 'mcp_servers.octryx-probe.tools.octryx_probe_ping.approval_mode="approve"' \
  "chame a tool octryx_probe_ping do servidor octryx-probe e responda apenas OK"

# C09: retomada não interativa (substituir <THREAD_ID> pelo thread_id retornado acima)
codex exec resume --json <THREAD_ID> "responda apenas RESUME_OK"

# C11: enfileirar mensagem numa thread
codex queue --thread <THREAD_ID> --message "responda apenas QUEUE_CMD_OK"

# C10: configurar timeout de tool MCP por sessão
codex exec --json -s read-only \
  -c 'mcp_servers.octryx-probe.command="python3"' \
  -c 'mcp_servers.octryx-probe.args=["spikes/harness-probes/common/test_mcp_server.py","spikes/harness-probes/codex/out/mcp_timeout.jsonl"]' \
  -c 'mcp_servers.octryx-probe.tool_timeout_sec=120' \
  "responda apenas TIMEOUT_CFG_OK"
```

## 2. Probe interativo no PTY com `CODEX_HOME` isolado por sessão (C06, C12–C15)

Para não alterar `~/.codex/config.toml` nem depender de aprovação persistida de confiança de pasta, o probe usa um `CODEX_HOME` temporário com symlink somente leitura para `~/.codex/auth.json`.

```bash
REAL_CWD=$(python3 -c 'import os; print(os.path.realpath("."))')
TMP_HOME=$(mktemp -d /tmp/octryx-codex-probe.XXXXXX)
trap "rm -rf '$TMP_HOME'" EXIT
ln -s ~/.codex/auth.json "$TMP_HOME/auth.json"
cat > "$TMP_HOME/config.toml" <<EOF
check_for_update_on_startup = false
notify = ["python3", "$REAL_CWD/spikes/harness-probes/common/hook_recorder.py", "notify", "$REAL_CWD/spikes/harness-probes/codex/out/notify_pty.jsonl"]

[projects."$REAL_CWD"]
trust_level = "trusted"
EOF

CODEX_HOME="$TMP_HOME" ./spikes/pty-lab/target/debug/pty-probe run --cols 120 --rows 40 \
  --out spikes/harness-probes/codex/out/pty2 \
  --script spikes/harness-probes/codex/probe-pty.probe \
  -- sh -c "cd '$REAL_CWD' && exec codex --no-daemon -a on-request -s read-only"
```

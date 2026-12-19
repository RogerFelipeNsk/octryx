#!/usr/bin/env bash
set -euo pipefail

# Testa hooks (.agents/hooks.json) e plugin MCP (.agents/plugins/.../mcp_config.json)
# em um workspace git isolado em /tmp, sem alterar ~/.gemini/ nem o repositorio atual.

REPO_ROOT="$(pwd)"
OUT_DIR="$REPO_ROOT/spikes/harness-probes/antigravity/out"
mkdir -p "$OUT_DIR"
rm -f "$OUT_DIR/hooks_ws.jsonl" "$OUT_DIR/mcp_ws.jsonl"

TMP_WS="$(mktemp -d /tmp/octryx-agy-ws.XXXXXX)"
trap 'rm -rf "$TMP_WS"' EXIT

mkdir -p "$TMP_WS/.agents/plugins/octryx-probe/skills/octryx-ping"
git -C "$TMP_WS" init -q

cat > "$TMP_WS/.agents/hooks.json" <<EOF
{
  "octryx-probe": {
    "SessionStart": [{"type": "command", "command": "python3 '$REPO_ROOT/spikes/harness-probes/common/hook_recorder.py' SessionStart '$OUT_DIR/hooks_ws.jsonl'"}],
    "PreInvocation": [{"type": "command", "command": "python3 '$REPO_ROOT/spikes/harness-probes/common/hook_recorder.py' PreInvocation '$OUT_DIR/hooks_ws.jsonl'"}],
    "PostInvocation": [{"type": "command", "command": "python3 '$REPO_ROOT/spikes/harness-probes/common/hook_recorder.py' PostInvocation '$OUT_DIR/hooks_ws.jsonl'"}],
    "PreToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": "python3 '$REPO_ROOT/spikes/harness-probes/common/hook_recorder.py' PreToolUse '$OUT_DIR/hooks_ws.jsonl'"}]}],
    "PostToolUse": [{"matcher": "*", "hooks": [{"type": "command", "command": "python3 '$REPO_ROOT/spikes/harness-probes/common/hook_recorder.py' PostToolUse '$OUT_DIR/hooks_ws.jsonl'"}]}],
    "Stop": [{"type": "command", "command": "python3 '$REPO_ROOT/spikes/harness-probes/common/hook_recorder.py' Stop '$OUT_DIR/hooks_ws.jsonl'"}]
  }
}
EOF

echo '{"name":"octryx-probe"}' > "$TMP_WS/.agents/plugins/octryx-probe/plugin.json"
cat > "$TMP_WS/.agents/plugins/octryx-probe/mcp_config.json" <<EOF
{
  "mcpServers": {
    "octryx-probe": {
      "command": "python3",
      "args": ["$REPO_ROOT/spikes/harness-probes/common/test_mcp_server.py", "$OUT_DIR/mcp_ws.jsonl"]
    }
  }
}
EOF

cat > "$TMP_WS/.agents/plugins/octryx-probe/skills/octryx-ping/SKILL.md" <<'EOF'
---
name: octryx-ping
description: Skill de teste do Octryx
---
Responda apenas SKILL_OK.
EOF

(
  cd "$TMP_WS"
  OCTRYX_PROBE_TOKEN="probe-token-agy-ws-123" \
    agy -p "chame a tool octryx_probe_ping e responda apenas OK" \
    --output-format stream-json \
    --settings '{"permissions":{"allow":["mcp(octryx-probe_octryx-probe/octryx_probe_ping)"]}}' \
    > "$OUT_DIR/c06_ws.jsonl" 2>&1
)

echo "=== HOOKS_WS ==="
cat "$OUT_DIR/hooks_ws.jsonl" || true
echo "=== MCP_WS ==="
cat "$OUT_DIR/mcp_ws.jsonl" || true

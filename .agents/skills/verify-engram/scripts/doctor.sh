#!/usr/bin/env bash
set -euo pipefail

# Read-only health check for an isolated Engram verification instance.
# Answers: "Is this instance healthy, isolated, and worth driving?"

if [[ $# -ne 1 || "$1" == "-h" || "$1" == "--help" ]]; then
    echo "Usage: doctor.sh <state.json>" >&2
    exit 2
fi

STATE_FILE="$1"
if [[ ! -f "$STATE_FILE" ]]; then
    echo "[FAIL] State file not found: $STATE_FILE" >&2
    exit 1
fi

FAILURES=0
ok() { printf '[OK]   %s\n' "$1"; }
fail() {
    printf '[FAIL] %s\n' "$1" >&2
    FAILURES=$((FAILURES + 1))
}

RUN_ID="$(jq -r '.run_id' "$STATE_FILE")"
REPO_ROOT="$(jq -r '.repo_root' "$STATE_FILE")"
WORKSPACE_VERSION="$(jq -r '.workspace_version' "$STATE_FILE")"
ENGRAM_BIN="$(jq -r '.engram_bin' "$STATE_FILE")"
VAULT_DIR="$(jq -r '.vault_dir' "$STATE_FILE")"
EVIDENCE_DIR="$(jq -r '.evidence_dir' "$STATE_FILE")"
DAEMON_PID="$(jq -r '.daemon_pid' "$STATE_FILE")"
DAEMON_PORT="$(jq -r '.daemon_port' "$STATE_FILE")"
DAEMON_URL="$(jq -r '.daemon_url' "$STATE_FILE")"
SYNC_PID="$(jq -r '.sync_server_pid // empty' "$STATE_FILE")"
SYNC_PORT="$(jq -r '.sync_server_port // empty' "$STATE_FILE")"
SYNC_URL="$(jq -r '.sync_server_url // empty' "$STATE_FILE")"
MACOS_PID="$(jq -r '.macos_pid // empty' "$STATE_FILE")"

echo "=== Engram Verification Doctor (run_id: ${RUN_ID}) ==="

# 1. Isolation guard: never drive ~/Engram or default port 47821
CANON_VAULT="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$VAULT_DIR")"
CANON_REAL_VAULT="$(python3 -c 'import os; print(os.path.realpath(os.path.expanduser("~/Engram")))')"
if [[ "$CANON_VAULT" == "$CANON_REAL_VAULT" ]]; then
    fail "Vault points at real user vault ($CANON_REAL_VAULT); refusing to drive."
elif [[ "$DAEMON_PORT" == "47821" ]]; then
    fail "Daemon port is default 47821; refusing to drive non-ephemeral port."
else
    ok "Isolation: temp vault ($VAULT_DIR) on ephemeral port $DAEMON_PORT"
fi

# 2. Daemon PID alive
if [[ -n "$DAEMON_PID" ]] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    ok "Daemon PID $DAEMON_PID is alive"
else
    fail "Daemon PID ${DAEMON_PID:-<unset>} is not running"
fi

# 3. Port owned by daemon PID
OWNING_PIDS="$(lsof -nP -iTCP:"$DAEMON_PORT" -sTCP:LISTEN -Fp 2>/dev/null | sed -n 's/^p//p' | tr '\n' ' ' || true)"
if [[ " $OWNING_PIDS " == *" $DAEMON_PID "* ]]; then
    ok "Port 127.0.0.1:${DAEMON_PORT} is owned by PID ${DAEMON_PID}"
else
    fail "Port ${DAEMON_PORT} is NOT owned by PID ${DAEMON_PID} (found: ${OWNING_PIDS:-none})"
fi

# 4. Binary version matches Cargo.toml workspace version
CARGO_VERSION="$(python3 - "$REPO_ROOT/Cargo.toml" <<'PY'
import re, sys
text = open(sys.argv[1], "r", encoding="utf-8").read()
m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', text)
print(m.group(1) if m else "")
PY
)"
if [[ -x "$ENGRAM_BIN" ]]; then
    BIN_VER_OUT="$("$ENGRAM_BIN" --version 2>/dev/null || true)"
    if [[ "$BIN_VER_OUT" == *"$CARGO_VERSION"* && "$WORKSPACE_VERSION" == "$CARGO_VERSION" ]]; then
        ok "Binary version matches workspace ($BIN_VER_OUT)"
    else
        fail "Binary version mismatch: bin='$BIN_VER_OUT', cargo='$CARGO_VERSION', state='$WORKSPACE_VERSION'"
    fi
else
    fail "Engram binary not executable: $ENGRAM_BIN"
fi

# 5. /api/health
HEALTH_RESP="$(curl -fsS --max-time 3 "${DAEMON_URL}/api/health" 2>/dev/null || true)"
if [[ "$(printf '%s' "$HEALTH_RESP" | jq -r '.ok // false' 2>/dev/null || echo false)" == "true" ]]; then
    ok "GET ${DAEMON_URL}/api/health -> {\"ok\":true}"
else
    fail "GET ${DAEMON_URL}/api/health failed (got: ${HEALTH_RESP:-<empty>})"
fi

# 6. /api/status
STATUS_RESP="$(curl -fsS --max-time 3 "${DAEMON_URL}/api/status" 2>/dev/null || true)"
if [[ -n "$STATUS_RESP" ]]; then
    ST_VER="$(printf '%s' "$STATUS_RESP" | jq -r '.version // empty' 2>/dev/null || true)"
    ST_VAULT="$(printf '%s' "$STATUS_RESP" | jq -r '.vault_dir // empty' 2>/dev/null || true)"
    ST_CAPS="$(printf '%s' "$STATUS_RESP" | jq -r '.capture_count // empty' 2>/dev/null || true)"
    CANON_ST_VAULT="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$ST_VAULT" 2>/dev/null || true)"
    if [[ "$ST_VER" == "$CARGO_VERSION" && "$CANON_ST_VAULT" == "$CANON_VAULT" && -n "$ST_CAPS" ]]; then
        ok "GET ${DAEMON_URL}/api/status -> v${ST_VER}, vault matches, captures=${ST_CAPS}"
    else
        fail "GET ${DAEMON_URL}/api/status mismatch (ver=${ST_VER}, vault=${ST_VAULT}, expected=${VAULT_DIR})"
    fi
else
    fail "GET ${DAEMON_URL}/api/status failed"
fi

# 7. Vault and evidence writability (read-only permission checks)
if [[ -d "$VAULT_DIR" && -w "$VAULT_DIR" && -w "${VAULT_DIR}/captures" && -f "${VAULT_DIR}/.engram/index.sqlite" ]]; then
    ok "Vault writable and SQLite index present (${VAULT_DIR}/.engram/index.sqlite)"
else
    fail "Vault directory missing, not writable, or index.sqlite missing: $VAULT_DIR"
fi

if [[ -d "$EVIDENCE_DIR" && -w "$EVIDENCE_DIR" ]]; then
    ok "Evidence directory ready ($EVIDENCE_DIR)"
else
    fail "Evidence directory missing or not writable: $EVIDENCE_DIR"
fi

# 8. Optional sync server check
if [[ -n "$SYNC_PID" ]]; then
    if kill -0 "$SYNC_PID" 2>/dev/null; then
        SYNC_OWNERS="$(lsof -nP -iTCP:"$SYNC_PORT" -sTCP:LISTEN -Fp 2>/dev/null | sed -n 's/^p//p' | tr '\n' ' ' || true)"
        S_HEALTH="$(curl -fsS --max-time 3 "${SYNC_URL}/health" 2>/dev/null || true)"
        if [[ " $SYNC_OWNERS " == *" $SYNC_PID "* && "$(printf '%s' "$S_HEALTH" | jq -r '.status // empty' 2>/dev/null || true)" == "ok" ]]; then
            ok "Sync server PID ${SYNC_PID} healthy on ${SYNC_URL}"
        else
            fail "Sync server PID ${SYNC_PID} port/health check failed on ${SYNC_URL}"
        fi
    else
        fail "Sync server PID ${SYNC_PID} is not running"
    fi
fi

# 9. Optional macOS app check
if [[ -n "$MACOS_PID" ]]; then
    if kill -0 "$MACOS_PID" 2>/dev/null; then
        ok "EngramMac PID ${MACOS_PID} is alive"
    else
        fail "EngramMac PID ${MACOS_PID} is not running"
    fi
fi

if [[ "$FAILURES" -gt 0 ]]; then
    echo "=== Doctor FAILED ($FAILURES issue(s)) ===" >&2
    exit 1
fi
echo "=== Doctor PASSED ==="

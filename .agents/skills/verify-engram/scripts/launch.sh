#!/usr/bin/env bash
set -euo pipefail

# Launch an isolated Engram verification instance:
# - Never touches ~/Engram or kills existing Engram processes.
# - Allocates ephemeral 127.0.0.1 ports and a disposable temp vault.
# - Creates a surviving evidence directory under /tmp/engram-verify-evidence/<run-id>/.
# - Writes exact PIDs and metadata to /tmp/engram-verify-run-<run-id>/state.json.
# - Prints state.json to stdout (progress logs go to stderr).

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd)"

RUN_ID=""
WITH_SYNC=0
WITH_MACOS=0
REBUILD=0
DEV_SPACE="${ENGRAM_DEV_SPACE:-}"

usage() {
    cat >&2 <<'EOF'
Usage: launch.sh [OPTIONS]

Options:
  --run-id <id>       Explicit run identifier (default: YYYYMMDD-HHMMSS-<pid>-<rand>)
  --with-sync         Also launch an isolated engram-server on a second free port
  --with-macos        Also launch EngramMac pointed at the isolated daemon via ENGRAM_DAEMON_URL
  --dev-space <id>    macOS ManagedSpaceID for DevSpace isolation (auto-picks Desktop 3 if available)
  --rebuild           Force cargo/swift rebuild even if debug binaries already exist
  -h, --help          Show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --run-id)
            RUN_ID="${2:-}"
            shift 2
            ;;
        --with-sync)
            WITH_SYNC=1
            shift
            ;;
        --with-macos)
            WITH_MACOS=1
            shift
            ;;
        --dev-space)
            DEV_SPACE="${2:-}"
            shift 2
            ;;
        --rebuild)
            REBUILD=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1" >&2
            usage
            exit 2
            ;;
    esac
done

for cmd in jq curl python3 lsof; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "[ERROR] Required tool not found on PATH: $cmd" >&2
        exit 1
    fi
done

if [[ -z "$RUN_ID" ]]; then
    RAND_HEX="$(python3 -c 'import secrets; print(secrets.token_hex(3))')"
    RUN_ID="$(date +%Y%m%d-%H%M%S)-${RAND_HEX}"
fi

if [[ ! "$RUN_ID" =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "[ERROR] Invalid --run-id '$RUN_ID' (use only [A-Za-z0-9._-])" >&2
    exit 2
fi

WORKSPACE_VERSION="$(python3 - "$REPO_ROOT/Cargo.toml" <<'PY'
import re, sys
text = open(sys.argv[1], "r", encoding="utf-8").read()
m = re.search(r'(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"', text)
if not m:
    sys.exit("Could not parse [workspace.package] version from Cargo.toml")
print(m.group(1))
PY
)"

ENGRAM_BIN="$REPO_ROOT/target/debug/engram"
SERVER_BIN="$REPO_ROOT/target/debug/engram-server"
MACOS_BIN="$REPO_ROOT/apps/macos/.build/debug/EngramMac"

if [[ "$REBUILD" -eq 1 || ! -x "$ENGRAM_BIN" ]]; then
    echo "[launch] Building engram-cli (debug)..." >&2
    (cd "$REPO_ROOT" && cargo build -p engram-cli) >&2
fi

if [[ "$WITH_SYNC" -eq 1 && ("$REBUILD" -eq 1 || ! -x "$SERVER_BIN") ]]; then
    echo "[launch] Building engram-server (debug)..." >&2
    (cd "$REPO_ROOT" && cargo build -p engram-server) >&2
fi

if [[ "$WITH_MACOS" -eq 1 && ("$REBUILD" -eq 1 || ! -x "$MACOS_BIN") ]]; then
    echo "[launch] Building EngramMac (debug)..." >&2
    if command -v xcrun >/dev/null 2>&1; then
        (cd "$REPO_ROOT/apps/macos" && xcrun swift build) >&2
    else
        (cd "$REPO_ROOT/apps/macos" && swift build) >&2
    fi
fi

free_port() {
    python3 -c '
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
port = s.getsockname()[1]
s.close()
print(port)
'
}

RUN_DIR="/tmp/engram-verify-run-${RUN_ID}"
VAULT_DIR="${RUN_DIR}/vault"
EVIDENCE_DIR="/tmp/engram-verify-evidence/${RUN_ID}"
STATE_FILE="${RUN_DIR}/state.json"
DAEMON_LOG="${RUN_DIR}/daemon.log"
APP_LOG_DIR="${RUN_DIR}/logs"
KEYCHAIN_FILE="${RUN_DIR}/keychain.json"

mkdir -p "$VAULT_DIR" "$EVIDENCE_DIR" "$APP_LOG_DIR"

SPAWNED_PIDS=()
cleanup_on_failure() {
    local rc=$?
    if [[ "$rc" -ne 0 ]]; then
        echo "[launch] Failed (exit $rc); terminating spawned processes..." >&2
        for p in "${SPAWNED_PIDS[@]:-}"; do
            if [[ -n "$p" ]] && kill -0 "$p" 2>/dev/null; then
                kill -TERM "$p" 2>/dev/null || true
                sleep 0.3
                kill -KILL "$p" 2>/dev/null || true
            fi
        done
        if [[ -f "$DAEMON_LOG" ]]; then
            echo "--- daemon.log ---" >&2
            tail -n 40 "$DAEMON_LOG" >&2 || true
        fi
    fi
}
trap cleanup_on_failure EXIT

echo "[launch] Initializing isolated vault at $VAULT_DIR" >&2
"$ENGRAM_BIN" --vault "$VAULT_DIR" init >&2

DAEMON_PORT="$(free_port)"
DAEMON_BIND="127.0.0.1:${DAEMON_PORT}"
DAEMON_URL="http://${DAEMON_BIND}"

# Never let an inherited ENGRAM_KEYCHAIN_BACKEND=default|macos touch the real macOS Keychain.
if [[ "${ENGRAM_KEYCHAIN_BACKEND:-}" == "none" ]]; then
    KEYCHAIN_BACKEND="none"
else
    KEYCHAIN_BACKEND="file:${KEYCHAIN_FILE}"
fi

echo "[launch] Starting isolated engram daemon on $DAEMON_URL" >&2
ENGRAM_KEYCHAIN_BACKEND="$KEYCHAIN_BACKEND" \
    "$ENGRAM_BIN" --vault "$VAULT_DIR" daemon --bind "$DAEMON_BIND" >"$DAEMON_LOG" 2>&1 &
DAEMON_PID=$!
SPAWNED_PIDS+=("$DAEMON_PID")

CANON_VAULT="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$VAULT_DIR")"

# Wait until BOTH /api/health and /api/status confirm usability against the temp vault
READY=0
for _ in $(seq 1 60); do
    if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
        echo "[launch] Daemon PID $DAEMON_PID exited prematurely." >&2
        exit 1
    fi
    HEALTH_BODY="$(curl -fsS --max-time 2 "${DAEMON_URL}/api/health" 2>/dev/null || true)"
    if [[ "$(printf '%s' "$HEALTH_BODY" | jq -r '.ok // false' 2>/dev/null || echo false)" == "true" ]]; then
        STATUS_BODY="$(curl -fsS --max-time 2 "${DAEMON_URL}/api/status" 2>/dev/null || true)"
        REPORTED_VAULT="$(printf '%s' "$STATUS_BODY" | jq -r '.vault_dir // empty' 2>/dev/null || true)"
        REPORTED_VER="$(printf '%s' "$STATUS_BODY" | jq -r '.version // empty' 2>/dev/null || true)"
        if [[ -n "$REPORTED_VAULT" && -n "$REPORTED_VER" && -f "${VAULT_DIR}/.engram/index.sqlite" ]]; then
            CANON_REPORTED="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$REPORTED_VAULT")"
            if [[ "$CANON_REPORTED" == "$CANON_VAULT" ]]; then
                READY=1
                break
            fi
        fi
    fi
    sleep 0.15
done

if [[ "$READY" -ne 1 ]]; then
    echo "[launch] Timed out waiting for Engram daemon on $DAEMON_URL to become ready." >&2
    exit 1
fi

SYNC_SERVER_PID="null"
SYNC_SERVER_PORT="null"
SYNC_SERVER_URL="null"
SYNC_SERVER_DIR="null"
SYNC_SERVER_LOG="null"

if [[ "$WITH_SYNC" -eq 1 ]]; then
    SYNC_PORT_NUM="$(free_port)"
    while [[ "$SYNC_PORT_NUM" == "$DAEMON_PORT" ]]; do
        SYNC_PORT_NUM="$(free_port)"
    done
    SYNC_DIR_PATH="${RUN_DIR}/sync-server"
    SYNC_LOG_PATH="${RUN_DIR}/sync-server.log"
    SYNC_URL_STR="http://127.0.0.1:${SYNC_PORT_NUM}"
    mkdir -p "$SYNC_DIR_PATH"

    echo "[launch] Starting isolated engram-server on $SYNC_URL_STR" >&2
    ENGRAM_SERVER_BIND="127.0.0.1:${SYNC_PORT_NUM}" \
        ENGRAM_PUBLIC_URL="$SYNC_URL_STR" \
        ENGRAM_SERVER_DATA_DIR="$SYNC_DIR_PATH" \
        "$SERVER_BIN" >"$SYNC_LOG_PATH" 2>&1 &
    SYNC_PID_NUM=$!
    SPAWNED_PIDS+=("$SYNC_PID_NUM")

    SYNC_READY=0
    for _ in $(seq 1 60); do
        if ! kill -0 "$SYNC_PID_NUM" 2>/dev/null; then
            echo "[launch] Sync server PID $SYNC_PID_NUM exited prematurely." >&2
            tail -n 40 "$SYNC_LOG_PATH" >&2 || true
            exit 1
        fi
        S_HEALTH="$(curl -fsS --max-time 2 "${SYNC_URL_STR}/health" 2>/dev/null || true)"
        if [[ "$(printf '%s' "$S_HEALTH" | jq -r '.status // empty' 2>/dev/null || true)" == "ok" ]]; then
            SYNC_READY=1
            break
        fi
        sleep 0.15
    done
    if [[ "$SYNC_READY" -ne 1 ]]; then
        echo "[launch] Timed out waiting for engram-server on $SYNC_URL_STR." >&2
        tail -n 40 "$SYNC_LOG_PATH" >&2 || true
        exit 1
    fi

    SYNC_SERVER_PID="$SYNC_PID_NUM"
    SYNC_SERVER_PORT="$SYNC_PORT_NUM"
    SYNC_SERVER_URL="$(jq -Rn --arg v "$SYNC_URL_STR" '$v')"
    SYNC_SERVER_DIR="$(jq -Rn --arg v "$SYNC_DIR_PATH" '$v')"
    SYNC_SERVER_LOG="$(jq -Rn --arg v "$SYNC_LOG_PATH" '$v')"
fi

MACOS_PID="null"
MACOS_LOG="null"

if [[ "$WITH_MACOS" -eq 1 ]]; then
    DEV_SPACE="$(python3 - "$DEV_SPACE" <<'PY'
import pathlib, plistlib, sys

MAX_U64 = (1 << 64) - 1
requested = sys.argv[1].strip()
p = pathlib.Path.home() / "Library/Preferences/com.apple.spaces.plist"
if not p.exists():
    print("[launch] Cannot locate com.apple.spaces.plist to verify an inactive Desktop space; refusing to launch EngramMac on the active desktop.", file=sys.stderr)
    sys.exit(1)

data = plistlib.loads(p.read_bytes())
monitors = data.get("SpacesDisplayConfiguration", {}).get("Management Data", {}).get("Monitors", [])
if not isinstance(monitors, list) or not monitors:
    print("[launch] com.apple.spaces.plist has no display monitor records; refusing to launch EngramMac.", file=sys.stderr)
    sys.exit(1)

active_ids = set()
regular_spaces = []
desktop3_id = None

def is_valid_space_id(v):
    return isinstance(v, int) and not isinstance(v, bool) and 1 <= v <= MAX_U64

for idx, m in enumerate(monitors):
    if not isinstance(m, dict):
        print(f"[launch] Malformed monitor entry {idx} in com.apple.spaces.plist; refusing to launch EngramMac.", file=sys.stderr)
        sys.exit(1)
    if "Collapsed Space" in m and "Spaces" not in m and "Current Space" not in m:
        # Collapsed historical entry for a disconnected display.
        continue
    raw_spaces = m.get("Spaces")
    if not isinstance(raw_spaces, list):
        print(f"[launch] Display {idx} has missing or malformed Spaces list; refusing to launch EngramMac.", file=sys.stderr)
        sys.exit(1)
    cur = m.get("Current Space")
    cur_id = cur.get("ManagedSpaceID") if isinstance(cur, dict) else None
    if not is_valid_space_id(cur_id):
        print(f"[launch] Display {idx} has no valid Current Space.ManagedSpaceID; refusing to launch EngramMac.", file=sys.stderr)
        sys.exit(1)
    active_ids.add(cur_id)
    spaces = [
        s for s in raw_spaces
        if isinstance(s, dict) and s.get("type", 0) == 0 and is_valid_space_id(s.get("ManagedSpaceID"))
    ]
    if desktop3_id is None and len(spaces) >= 3:
        desktop3_id = spaces[2]["ManagedSpaceID"]
    regular_spaces.extend(s["ManagedSpaceID"] for s in spaces)

if not active_ids or not regular_spaces:
    print("[launch] com.apple.spaces.plist has no active display or regular Desktop spaces; refusing to launch EngramMac.", file=sys.stderr)
    sys.exit(1)

if requested:
    if not requested.isdigit():
        print(f"[launch] Invalid --dev-space value '{requested}' (expected a positive UInt64 ManagedSpaceID).", file=sys.stderr)
        sys.exit(1)
    space_id = int(requested)
    if not (1 <= space_id <= MAX_U64):
        print(f"[launch] --dev-space value '{requested}' exceeds UInt64 range; refusing to launch EngramMac.", file=sys.stderr)
        sys.exit(1)
    if space_id in active_ids:
        print(f"[launch] Refusing to launch EngramMac on active Desktop space {space_id}; pass an inactive space ID.", file=sys.stderr)
        sys.exit(1)
    if space_id not in regular_spaces:
        print(f"[launch] Desktop space {space_id} does not exist in com.apple.spaces.plist; refusing to launch EngramMac.", file=sys.stderr)
        sys.exit(1)
    print(space_id)
    sys.exit(0)

if desktop3_id is not None and desktop3_id not in active_ids:
    print(desktop3_id)
    sys.exit(0)

for sid in regular_spaces:
    if sid not in active_ids:
        print(sid)
        sys.exit(0)

print("[launch] No inactive Desktop space is available; refusing to launch EngramMac on the active desktop with global hotkeys. Add a second Desktop space and retry.", file=sys.stderr)
sys.exit(1)
PY
    )"
    if [[ ! "$DEV_SPACE" =~ ^[1-9][0-9]*$ ]]; then
        echo "[launch] Failed to resolve a valid inactive ENGRAM_DEV_SPACE." >&2
        exit 1
    fi
    MACOS_LOG_PATH="${RUN_DIR}/macos.log"
    echo "[launch] Starting EngramMac pointed at $DAEMON_URL (dev_space=$DEV_SPACE)" >&2
    env \
        ENGRAM_DAEMON_URL="$DAEMON_URL" \
        ENGRAM_BIN="$ENGRAM_BIN" \
        ENGRAM_LOG_DIR="$APP_LOG_DIR" \
        ENGRAM_KEYCHAIN_BACKEND="$KEYCHAIN_BACKEND" \
        ENGRAM_DEV_SPACE="$DEV_SPACE" \
        ${ENGRAM_DEV_ONBOARDING:+ENGRAM_DEV_ONBOARDING="$ENGRAM_DEV_ONBOARDING"} \
        ${ENGRAM_DEV_SETTINGS:+ENGRAM_DEV_SETTINGS="$ENGRAM_DEV_SETTINGS"} \
        ${ENGRAM_DEV_CAPTURE:+ENGRAM_DEV_CAPTURE="$ENGRAM_DEV_CAPTURE"} \
        ${ENGRAM_START_TAB:+ENGRAM_START_TAB="$ENGRAM_START_TAB"} \
        ENGRAM_SKIP_ONBOARDING="${ENGRAM_SKIP_ONBOARDING:-1}" \
        "$MACOS_BIN" >"$MACOS_LOG_PATH" 2>&1 &
    MACOS_PID_NUM=$!
    SPAWNED_PIDS+=("$MACOS_PID_NUM")

    # Wait briefly for process stability (window may take ~1s to appear on WindowServer)
    sleep 1.2
    if ! kill -0 "$MACOS_PID_NUM" 2>/dev/null; then
        echo "[launch] EngramMac PID $MACOS_PID_NUM exited prematurely." >&2
        tail -n 40 "$MACOS_LOG_PATH" >&2 || true
        exit 1
    fi
    MACOS_PID="$MACOS_PID_NUM"
    MACOS_LOG="$(jq -Rn --arg v "$MACOS_LOG_PATH" '$v')"
fi

STARTED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

jq -n \
    --arg run_id "$RUN_ID" \
    --arg started_at "$STARTED_AT" \
    --arg repo_root "$REPO_ROOT" \
    --arg workspace_version "$WORKSPACE_VERSION" \
    --arg state_file "$STATE_FILE" \
    --arg run_dir "$RUN_DIR" \
    --arg vault_dir "$VAULT_DIR" \
    --arg evidence_dir "$EVIDENCE_DIR" \
    --arg engram_bin "$ENGRAM_BIN" \
    --arg server_bin "$SERVER_BIN" \
    --arg macos_bin "$MACOS_BIN" \
    --arg daemon_url "$DAEMON_URL" \
    --arg daemon_log "$DAEMON_LOG" \
    --argjson daemon_pid "$DAEMON_PID" \
    --argjson daemon_port "$DAEMON_PORT" \
    --argjson sync_server_pid "$SYNC_SERVER_PID" \
    --argjson sync_server_port "$SYNC_SERVER_PORT" \
    --argjson sync_server_url "$SYNC_SERVER_URL" \
    --argjson sync_server_dir "$SYNC_SERVER_DIR" \
    --argjson sync_server_log "$SYNC_SERVER_LOG" \
    --argjson macos_pid "$MACOS_PID" \
    --argjson macos_log "$MACOS_LOG" \
    '{
        run_id: $run_id,
        started_at: $started_at,
        repo_root: $repo_root,
        workspace_version: $workspace_version,
        state_file: $state_file,
        run_dir: $run_dir,
        vault_dir: $vault_dir,
        evidence_dir: $evidence_dir,
        engram_bin: $engram_bin,
        server_bin: $server_bin,
        macos_bin: $macos_bin,
        daemon_pid: $daemon_pid,
        daemon_port: $daemon_port,
        daemon_url: $daemon_url,
        daemon_log: $daemon_log,
        sync_server_pid: $sync_server_pid,
        sync_server_port: $sync_server_port,
        sync_server_url: $sync_server_url,
        sync_server_dir: $sync_server_dir,
        sync_server_log: $sync_server_log,
        macos_pid: $macos_pid,
        macos_log: $macos_log,
        extra_pids: []
    }' >"$STATE_FILE"

trap - EXIT
echo "[launch] Ready. State file: $STATE_FILE" >&2
cat "$STATE_FILE"

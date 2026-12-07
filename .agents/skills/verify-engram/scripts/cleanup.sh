#!/usr/bin/env bash
set -euo pipefail

# Tear down ONLY the processes and disposable scratch directory started by a verification run.
# NEVER uses pkill/killall. NEVER touches ~/Engram. NEVER deletes the evidence directory.

if [[ $# -ne 1 || "$1" == "-h" || "$1" == "--help" ]]; then
    echo "Usage: cleanup.sh <state.json>" >&2
    exit 2
fi

STATE_FILE="$1"
if [[ ! -f "$STATE_FILE" ]]; then
    echo "[cleanup] State file not found (already cleaned up?): $STATE_FILE" >&2
    exit 1
fi

RUN_ID="$(jq -r '.run_id' "$STATE_FILE")"
RUN_DIR="$(jq -r '.run_dir' "$STATE_FILE")"
VAULT_DIR="$(jq -r '.vault_dir' "$STATE_FILE")"
EVIDENCE_DIR="$(jq -r '.evidence_dir' "$STATE_FILE")"

mapfile_compat() {
    jq -r '
        [ .macos_pid, .daemon_pid, .sync_server_pid ] + (.extra_pids // [])
        | map(select(. != null and (type == "number" or (type == "string" and test("^[0-9]+$")))))
        | unique
        | .[]
    ' "$STATE_FILE"
}

echo "=== Engram Verification Cleanup (run_id: ${RUN_ID}) ==="

PIDS=()
while IFS= read -r pid; do
    [[ -n "$pid" ]] && PIDS+=("$pid")
done < <(mapfile_compat)

STILL_ALIVE=0
for pid in "${PIDS[@]:-}"; do
    [[ -z "$pid" ]] && continue
    if kill -0 "$pid" 2>/dev/null; then
        echo "[cleanup] Sending SIGTERM to PID $pid"
        kill -TERM "$pid" 2>/dev/null || true
        for _ in $(seq 1 30); do
            if ! kill -0 "$pid" 2>/dev/null; then
                break
            fi
            sleep 0.1
        done
        if kill -0 "$pid" 2>/dev/null; then
            echo "[cleanup] PID $pid did not exit after SIGTERM; sending SIGKILL"
            kill -KILL "$pid" 2>/dev/null || true
            sleep 0.2
        fi
        if kill -0 "$pid" 2>/dev/null; then
            echo "[FAIL] PID $pid is still alive after SIGKILL" >&2
            STILL_ALIVE=1
        else
            echo "[OK]   PID $pid stopped"
        fi
    else
        echo "[OK]   PID $pid already exited"
    fi
done

# Safety guards before deleting scratch run_dir
CANON_RUN="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$RUN_DIR")"
CANON_REAL_VAULT="$(python3 -c 'import os; print(os.path.realpath(os.path.expanduser("~/Engram")))')"
CANON_EVIDENCE="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$EVIDENCE_DIR")"

if [[ "$RUN_DIR" != /tmp/engram-verify-run-* ]]; then
    echo "[FAIL] Refusing to remove unexpected run_dir: $RUN_DIR" >&2
    exit 1
fi
if [[ "$CANON_RUN" == "$CANON_REAL_VAULT"* ]]; then
    echo "[FAIL] Refusing to remove path overlapping real user vault: $CANON_RUN" >&2
    exit 1
fi
if [[ "$CANON_EVIDENCE" == "$CANON_RUN"* ]]; then
    echo "[FAIL] Refusing to remove run_dir because evidence_dir is inside it!" >&2
    exit 1
fi

rm -rf "$RUN_DIR"
echo "[OK]   Removed disposable run dir and temp vault: $RUN_DIR (vault was: $VAULT_DIR)"

if [[ -d "$EVIDENCE_DIR" ]]; then
    FILE_COUNT="$(find "$EVIDENCE_DIR" -type f | wc -l | tr -d ' ')"
    echo "[OK]   Evidence preserved at: $EVIDENCE_DIR ($FILE_COUNT file(s))"
else
    echo "[WARN] Evidence directory does not exist: $EVIDENCE_DIR" >&2
fi

if [[ "$STILL_ALIVE" -ne 0 ]]; then
    exit 1
fi
echo "=== Cleanup COMPLETE ==="

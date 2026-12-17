#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 1 || "$1" == "-h" || "$1" == "--help" ]]; then
    echo "Usage: render-ui-snapshots.sh <output-dir> [--rebuild]" >&2
    exit 2
fi

OUT_DIR="$1"
REBUILD=0
if [[ "${2:-}" == "--rebuild" ]]; then
    REBUILD=1
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../../.." && pwd)"
MACOS_BIN="$REPO_ROOT/apps/macos/.build/debug/ThatThingMac"

if [[ "$REBUILD" -eq 1 || ! -x "$MACOS_BIN" ]]; then
    echo "[snapshots] Building ThatThingMac (debug)..." >&2
    if command -v xcrun >/dev/null 2>&1; then
        (cd "$REPO_ROOT/apps/macos" && xcrun swift build) >&2
    else
        (cd "$REPO_ROOT/apps/macos" && swift build) >&2
    fi
fi

mkdir -p "$OUT_DIR"
TMP_LOG_DIR="$(mktemp -d /tmp/thatthing-snapshot-logs.XXXXXX)"
trap 'rm -rf "$TMP_LOG_DIR"' EXIT

THATTHING_DEV_SNAPSHOT_DIR="$OUT_DIR" \
    THATTHING_LOG_DIR="$TMP_LOG_DIR" \
    THATTHING_KEYCHAIN_BACKEND=none \
    "$MACOS_BIN"

COUNT="$(find "$OUT_DIR" -maxdepth 1 -name '*.png' -size +0c | wc -l | tr -d ' ')"
if [[ "$COUNT" -lt 1 ]]; then
    echo "[snapshots] No PNG snapshots produced in $OUT_DIR" >&2
    exit 1
fi

echo "[snapshots] Rendered $COUNT PNG snapshot(s) in $OUT_DIR:"
ls -lh "$OUT_DIR"/*.png

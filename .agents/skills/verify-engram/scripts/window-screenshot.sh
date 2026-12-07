#!/usr/bin/env bash
set -euo pipefail

# Capture a live macOS window screenshot for a specific EngramMac PID using CGWindowListCopyWindowInfo
# and `screencapture -l <wid> -o`.
#
# Usage:
#   window-screenshot.sh <pid> <output.png> [--floating | --main]
#
# Modes:
#   --main      (default) Capture the largest standard-layer (layer 0) window owned by <pid>
#   --floating  Capture the floating HUD panel (layer > 0) owned by <pid>

if [[ $# -lt 2 ]]; then
    echo "Usage: window-screenshot.sh <pid> <output.png> [--main | --floating]" >&2
    exit 2
fi

TARGET_PID="$1"
OUTPUT_PNG="$2"
MODE="${3:---main}"

if ! [[ "$TARGET_PID" =~ ^[0-9]+$ ]]; then
    echo "[ERROR] PID must be numeric: $TARGET_PID" >&2
    exit 2
fi
if ! kill -0 "$TARGET_PID" 2>/dev/null; then
    echo "[ERROR] PID $TARGET_PID is not running" >&2
    exit 1
fi

mkdir -p "$(dirname "$OUTPUT_PNG")"

WID="$(xcrun swift - "$TARGET_PID" "$MODE" <<'SWIFT'
import CoreGraphics
import Foundation

let pid = Int32(CommandLine.arguments[1]) ?? -1
let mode = CommandLine.arguments[2]

let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
guard let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
    fputs("Failed to query CGWindowListCopyWindowInfo\n", stderr)
    exit(1)
}

struct Candidate {
    let id: Int
    let layer: Int
    let area: Double
    let title: String
}

var matches: [Candidate] = []
for info in list {
    guard let ownerPid = info[kCGWindowOwnerPID as String] as? Int32, ownerPid == pid else { continue }
    guard let wid = info[kCGWindowNumber as String] as? Int else { continue }
    let layer = info[kCGWindowLayer as String] as? Int ?? 0
    let alpha = info[kCGWindowAlpha as String] as? Double ?? 1.0
    guard alpha > 0.05 else { continue }
    guard let bounds = info[kCGWindowBounds as String] as? [String: Any],
          let w = bounds["Width"] as? Double,
          let h = bounds["Height"] as? Double,
          w >= 100, h >= 80 else { continue }
    let title = info[kCGWindowName as String] as? String ?? ""
    if mode == "--floating" {
        if layer > 0 { matches.append(Candidate(id: wid, layer: layer, area: w * h, title: title)) }
    } else {
        if layer == 0 { matches.append(Candidate(id: wid, layer: layer, area: w * h, title: title)) }
    }
}

guard let best = matches.max(by: { $0.area < $1.area }) else {
    fputs("No matching on-screen window found for PID \(pid) with mode \(mode)\n", stderr)
    exit(1)
}
print(best.id)
SWIFT
)"

if [[ -z "$WID" ]]; then
    echo "[ERROR] Could not resolve window ID for PID $TARGET_PID ($MODE)" >&2
    exit 1
fi

screencapture -l "$WID" -o -x "$OUTPUT_PNG"
if [[ ! -s "$OUTPUT_PNG" ]]; then
    echo "[ERROR] screencapture produced an empty file: $OUTPUT_PNG" >&2
    exit 1
fi

echo "Captured PID=$TARGET_PID WID=$WID ($MODE) -> $OUTPUT_PNG"

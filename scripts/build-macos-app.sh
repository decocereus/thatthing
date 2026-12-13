#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
echo "==> Building the thing CLI..."
(cd "$ROOT_DIR" && cargo build --release -p engram-cli -p engram-tunnel)
CLOUDFLARED_BIN="${CLOUDFLARED_BIN:-$(command -v cloudflared || true)}"
if [[ ! -x "$CLOUDFLARED_BIN" ]]; then
    echo "Building Engram requires cloudflared. Install it with brew install cloudflared." >&2
    exit 1
fi
CF_PREFIX="$(dirname "$(dirname "$(realpath "$CLOUDFLARED_BIN")")")"
CF_LICENSE="${CLOUDFLARED_LICENSE:-$CF_PREFIX/LICENSE}"
test -f "$CF_LICENSE" || {
    echo "Set CLOUDFLARED_LICENSE to the cloudflared Apache license file." >&2
    exit 1
}

echo "==> Building That Thing for Mac..."
if command -v xcrun >/dev/null 2>&1; then
    (cd "$ROOT_DIR/apps/macos" && xcrun swift build -c release)
else
    (cd "$ROOT_DIR/apps/macos" && swift build -c release)
fi

APP_DIR="${ENGRAM_APP_OUTPUT:-$ROOT_DIR/apps/macos/That Thing.app}"
if [[ "$APP_DIR" != /*/"That Thing.app" || "$APP_DIR" == /Applications/* ]]; then
    echo "Choose a local build directory ending in /That Thing.app" >&2
    exit 1
fi
if [[ -e "$APP_DIR" && -n "${ENGRAM_APP_OUTPUT:-}" ]]; then
    echo "Output already exists: $APP_DIR" >&2
    exit 1
fi
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/apps/macos/.build/release/EngramMac" "$APP_DIR/Contents/MacOS/That Thing"
cp "$ROOT_DIR/target/release/engram" "$APP_DIR/Contents/Resources/thing"
cp "$ROOT_DIR/target/release/engram-tunnel" "$APP_DIR/Contents/Resources/thing-tunnel"
cp "$CLOUDFLARED_BIN" "$APP_DIR/Contents/Resources/cloudflared"
cp "$CF_LICENSE" "$APP_DIR/Contents/Resources/cloudflared-LICENSE"
chmod u+w "$APP_DIR/Contents/Resources/cloudflared"
chmod +x "$APP_DIR/Contents/MacOS/That Thing" "$APP_DIR/Contents/Resources/thing"
cp -R "$ROOT_DIR/apps/macos/Sources/EngramMac/Resources/Fonts" "$APP_DIR/Contents/Resources/Fonts"
cp -R "$ROOT_DIR/apps/macos/Sources/EngramMac/Resources/Artwork" "$APP_DIR/Contents/Resources/Artwork"
cp "$ROOT_DIR/apps/macos/Engram.icns" "$APP_DIR/Contents/Resources/ThatThing.icns"

cat >"$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIconFile</key>
    <string>ThatThing.icns</string>
    <key>CFBundleName</key>
    <string>That Thing</string>
    <key>CFBundleDisplayName</key>
    <string>That Thing</string>
    <key>CFBundleIdentifier</key>
    <string>ai.engram.macos</string>
    <key>CFBundleVersion</key>
    <string>2.0.1</string>
    <key>CFBundleShortVersionString</key>
    <string>2.0.1</string>
    <key>CFBundleExecutable</key>
    <string>That Thing</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSMinimumSystemVersion</key>
    <string>14.0</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>That Thing reads the active browser tab URL and title when you trigger Quick Capture.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>That Thing captures screen regions when you take a screenshot from Quick Capture.</string>
</dict>
</plist>
PLIST

# Sign with a stable local certificate when available so macOS TCC remembers permissions
# (Automation, Accessibility, Screen Recording, Files) across rebuilds.
SIGN_IDENTITY="${ENGRAM_CODESIGN_IDENTITY:-}"
if [ -z "$SIGN_IDENTITY" ] && command -v security >/dev/null 2>&1; then
    IDENTITIES="$(security find-identity -v -p codesigning 2>/dev/null || true)"
    SIGN_IDENTITY="$(printf '%s\n' "$IDENTITIES" | sed -n 's/.*"Developer ID Application: \([^"]*\)".*/Developer ID Application: \1/p' | head -n 1)"
    if [ -z "$SIGN_IDENTITY" ]; then
        SIGN_IDENTITY="$(printf '%s\n' "$IDENTITIES" | sed -n 's/.*"Apple Development: \([^"]*\)".*/Apple Development: \1/p' | head -n 1)"
    fi
fi

for helper in thing-tunnel cloudflared; do
    codesign --force --timestamp=none --sign "${SIGN_IDENTITY:--}" "$APP_DIR/Contents/Resources/$helper"
done
if [ -n "$SIGN_IDENTITY" ]; then
    echo "==> Code-signing with: $SIGN_IDENTITY"
    codesign --force --timestamp=none --sign "$SIGN_IDENTITY" "$APP_DIR/Contents/Resources/thing"
    codesign --force --timestamp=none --sign "$SIGN_IDENTITY" "$APP_DIR"
else
    echo "==> Code-signing ad-hoc (no Developer ID / Apple Development certificate found; TCC permissions may re-prompt after rebuilds)"
    codesign --force --sign - "$APP_DIR/Contents/Resources/thing"
    codesign --force --sign - "$APP_DIR"
fi

codesign --verify --deep --strict "$APP_DIR"
echo "==> Built $APP_DIR"

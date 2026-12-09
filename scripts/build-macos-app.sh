#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
echo "==> Building Rust core (engram)..."
(cd "$ROOT_DIR" && cargo build --release -p engram-cli)

echo "==> Building native SwiftUI Mac app (EngramMac)..."
if command -v xcrun >/dev/null 2>&1; then
    (cd "$ROOT_DIR/apps/macos" && xcrun swift build -c release)
else
    (cd "$ROOT_DIR/apps/macos" && swift build -c release)
fi

APP_DIR="$ROOT_DIR/apps/macos/Engram.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/apps/macos/.build/release/EngramMac" "$APP_DIR/Contents/MacOS/EngramMac"
cp "$ROOT_DIR/target/release/engram" "$APP_DIR/Contents/Resources/engram"
chmod +x "$APP_DIR/Contents/MacOS/EngramMac" "$APP_DIR/Contents/Resources/engram"
# Bundled typefaces (Geist, Bricolage Grotesque; SIL OFL). Typeface.swift registers them at launch.
cp -R "$ROOT_DIR/apps/macos/Sources/EngramMac/Resources/Fonts" "$APP_DIR/Contents/Resources/Fonts"

cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>Engram</string>
    <key>CFBundleDisplayName</key>
    <string>Engram</string>
    <key>CFBundleIdentifier</key>
    <string>ai.engram.macos</string>
    <key>CFBundleVersion</key>
    <string>0.1.0</string>
    <key>CFBundleShortVersionString</key>
    <string>0.1.0</string>
    <key>CFBundleExecutable</key>
    <string>EngramMac</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSMinimumSystemVersion</key>
    <string>14.0</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>Engram reads the active browser tab URL and title when you trigger Quick Capture.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>Engram captures screen regions when you take a screenshot from Quick Capture.</string>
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

if [ -n "$SIGN_IDENTITY" ]; then
    echo "==> Code-signing with: $SIGN_IDENTITY"
    codesign --force --timestamp=none --sign "$SIGN_IDENTITY" "$APP_DIR/Contents/Resources/engram"
    codesign --force --timestamp=none --sign "$SIGN_IDENTITY" "$APP_DIR"
else
    echo "==> Code-signing ad-hoc (no Developer ID / Apple Development certificate found; TCC permissions may re-prompt after rebuilds)"
    codesign --force --sign - "$APP_DIR/Contents/Resources/engram"
    codesign --force --sign - "$APP_DIR"
fi

codesign --verify --deep --strict "$APP_DIR"
echo "==> Built $APP_DIR"

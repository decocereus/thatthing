#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
echo "==> Building Rust core (engram + engram-server)..."
(cd "$ROOT_DIR" && cargo build --release -p engram-cli -p engram-server)

echo "==> Building native SwiftUI Mac app (EngramMac)..."
(cd "$ROOT_DIR/apps/macos" && swift build -c release)

APP_DIR="$ROOT_DIR/apps/macos/Engram.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$ROOT_DIR/apps/macos/.build/release/EngramMac" "$APP_DIR/Contents/MacOS/EngramMac"
cp "$ROOT_DIR/target/release/engram" "$APP_DIR/Contents/Resources/engram"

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
</dict>
</plist>
PLIST

echo "==> Built $APP_DIR"

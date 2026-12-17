#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/build-macos-app.sh [--release]

Builds "That Thing.app" with the thing CLI, thing-tunnel, cloudflared and Sparkle inside.
The version comes from apps/macos/version.env.

Without --release the app is signed for local use: a Developer ID or Apple Development
certificate if one is installed, ad-hoc otherwise.
With --release it must be signed with a Developer ID Application certificate, using the
hardened runtime and secure timestamps, ready for notarization.

Environment:
  THATTHING_APP_OUTPUT         Where to write the app; must end in "/That Thing.app" and must not exist yet.
  THATTHING_CODESIGN_IDENTITY  Signing identity to use instead of the first one found.
  CLOUDFLARED_BIN              cloudflared binary to bundle (default: the one on PATH).
  CLOUDFLARED_LICENSE          cloudflared license file (default: next to the Homebrew install).
EOF
}

RELEASE=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --release) RELEASE=1 ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            exit 2
            ;;
    esac
    shift
done

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MAC_DIR="$ROOT_DIR/apps/macos"
FEED_URL="https://thatthing.app/appcast.xml"
SPARKLE_PUBLIC_KEY="P6k2QXSkqJHw+4aKsRWnFz+KYqAisr79cLDt+Ql97HU="

version_value() {
    sed -n "s/^$1=//p" "$MAC_DIR/version.env" | tail -n 1
}
THING_VERSION="$(version_value THING_VERSION)"
THING_BUILD="$(version_value THING_BUILD)"
if [[ ! "$THING_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ || ! "$THING_BUILD" =~ ^[0-9]+$ ]]; then
    echo "apps/macos/version.env needs THING_VERSION=X.Y.Z and THING_BUILD=<integer>" >&2
    exit 1
fi

SIGN_IDENTITY="${THATTHING_CODESIGN_IDENTITY:-}"
if [[ -z "$SIGN_IDENTITY" ]] && command -v security >/dev/null 2>&1; then
    IDENTITIES="$(security find-identity -v -p codesigning 2>/dev/null || true)"
    SIGN_IDENTITY="$(printf '%s\n' "$IDENTITIES" | sed -n 's/.*"Developer ID Application: \([^"]*\)".*/Developer ID Application: \1/p' | head -n 1)"
    if [[ -z "$SIGN_IDENTITY" && "$RELEASE" == 0 ]]; then
        SIGN_IDENTITY="$(printf '%s\n' "$IDENTITIES" | sed -n 's/.*"Apple Development: \([^"]*\)".*/Apple Development: \1/p' | head -n 1)"
    fi
fi
if [[ "$RELEASE" == 1 && "$SIGN_IDENTITY" != "Developer ID Application:"* ]]; then
    echo "A release build needs a Developer ID Application certificate (found: ${SIGN_IDENTITY:-none})." >&2
    exit 1
fi

echo "==> Building the thing CLI..."
(cd "$ROOT_DIR" && cargo build --release -p thatthing-cli -p thatthing-tunnel)
CLOUDFLARED_BIN="${CLOUDFLARED_BIN:-$(command -v cloudflared || true)}"
if [[ ! -x "$CLOUDFLARED_BIN" ]]; then
    echo "Building That Thing requires cloudflared. Install it with brew install cloudflared." >&2
    exit 1
fi
CF_PREFIX="$(dirname "$(dirname "$(realpath "$CLOUDFLARED_BIN")")")"
CF_LICENSE="${CLOUDFLARED_LICENSE:-$CF_PREFIX/LICENSE}"
test -f "$CF_LICENSE" || {
    echo "Set CLOUDFLARED_LICENSE to the cloudflared Apache license file." >&2
    exit 1
}

echo "==> Building That Thing $THING_VERSION ($THING_BUILD) for Mac..."
(cd "$MAC_DIR" && xcrun swift build -c release)
BIN_DIR="$(cd "$MAC_DIR" && xcrun swift build -c release --show-bin-path)"
test -d "$BIN_DIR/Sparkle.framework" || {
    echo "Sparkle.framework is missing from $BIN_DIR" >&2
    exit 1
}

APP_DIR="${THATTHING_APP_OUTPUT:-$MAC_DIR/That Thing.app}"
if [[ "$APP_DIR" != /*/"That Thing.app" || "$APP_DIR" == /Applications/* ]]; then
    echo "Choose a local build directory ending in /That Thing.app" >&2
    exit 1
fi
if [[ -e "$APP_DIR" && -n "${THATTHING_APP_OUTPUT:-}" ]]; then
    echo "Output already exists: $APP_DIR" >&2
    exit 1
fi
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources" "$APP_DIR/Contents/Frameworks"

cp "$BIN_DIR/ThatThingMac" "$APP_DIR/Contents/MacOS/That Thing"
ditto "$BIN_DIR/Sparkle.framework" "$APP_DIR/Contents/Frameworks/Sparkle.framework"
cp "$ROOT_DIR/target/release/thing" "$APP_DIR/Contents/Resources/thing"
cp "$ROOT_DIR/target/release/thing-tunnel" "$APP_DIR/Contents/Resources/thing-tunnel"
cp "$CLOUDFLARED_BIN" "$APP_DIR/Contents/Resources/cloudflared"
cp "$CF_LICENSE" "$APP_DIR/Contents/Resources/cloudflared-LICENSE"
chmod u+w "$APP_DIR/Contents/Resources/cloudflared"
chmod +x "$APP_DIR/Contents/MacOS/That Thing" "$APP_DIR/Contents/Resources/thing"
cp -R "$MAC_DIR/Sources/ThatThingMac/Resources/Fonts" "$APP_DIR/Contents/Resources/Fonts"
cp -R "$MAC_DIR/Sources/ThatThingMac/Resources/Artwork" "$APP_DIR/Contents/Resources/Artwork"
cp "$MAC_DIR/ThatThing.icns" "$APP_DIR/Contents/Resources/ThatThing.icns"

cat >"$APP_DIR/Contents/Info.plist" <<PLIST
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
    <string>app.thatthing.mac</string>
    <key>CFBundleVersion</key>
    <string>${THING_BUILD}</string>
    <key>CFBundleShortVersionString</key>
    <string>${THING_VERSION}</string>
    <key>CFBundleExecutable</key>
    <string>That Thing</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.productivity</string>
    <key>LSMinimumSystemVersion</key>
    <string>14.0</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>That Thing reads the active browser tab URL and title when you trigger Quick Capture.</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>That Thing captures screen regions when you take a screenshot from Quick Capture.</string>
    <key>SUFeedURL</key>
    <string>${FEED_URL}</string>
    <key>SUPublicEDKey</key>
    <string>${SPARKLE_PUBLIC_KEY}</string>
    <key>SUEnableAutomaticChecks</key>
    <true/>
    <key>SUScheduledCheckInterval</key>
    <integer>86400</integer>
    <key>SUVerifyUpdateBeforeExtraction</key>
    <true/>
    <key>SURequireSignedFeed</key>
    <true/>
    <key>SURequireFeedBundleIdentifier</key>
    <true/>
    <key>SUAllowsPackageUpdates</key>
    <false/>
</dict>
</plist>
PLIST
plutil -lint "$APP_DIR/Contents/Info.plist" >/dev/null

# Sign inside-out: each bundle must be signed before the bundle that contains it.
SIGN_FLAGS=(--force --sign "${SIGN_IDENTITY:--}")
if [[ "$RELEASE" == 1 ]]; then
    SIGN_FLAGS+=(--options runtime --timestamp)
else
    SIGN_FLAGS+=(--timestamp=none)
fi
sign() {
    codesign "${SIGN_FLAGS[@]}" "$@"
}

echo "==> Code-signing with: ${SIGN_IDENTITY:-ad-hoc (no Developer ID / Apple Development certificate found; TCC permissions may re-prompt after rebuilds)}"
SPARKLE="$APP_DIR/Contents/Frameworks/Sparkle.framework"
sign "$SPARKLE/Versions/B/XPCServices/Installer.xpc"
sign --preserve-metadata=entitlements "$SPARKLE/Versions/B/XPCServices/Downloader.xpc"
sign "$SPARKLE/Versions/B/Autoupdate"
sign "$SPARKLE/Versions/B/Updater.app"
sign "$SPARKLE"
for helper in thing thing-tunnel cloudflared; do
    sign "$APP_DIR/Contents/Resources/$helper"
done
sign --entitlements "$MAC_DIR/ThatThing.entitlements" "$APP_DIR"

codesign --verify --deep --strict "$APP_DIR"
echo "==> Built $APP_DIR ($THING_VERSION, build $THING_BUILD)"

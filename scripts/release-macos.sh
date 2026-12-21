#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/release-macos.sh [--skip-notarize] [--allow-dirty] [--force]

Builds a signed That Thing release for the version in apps/macos/version.env and writes
dist/<version>/:
  That Thing.app          the signed (and, unless --skip-notarize, stapled) app
  ThatThing-<version>.zip the Sparkle update archive
  ThatThing-<version>.dmg the first-install disk image
  appcast.xml             the signed Sparkle feed with download links to the GitHub release
  release-notes.md        the notes from docs/release-notes/<version>.md

Options:
  --skip-notarize  Skip notarization and stapling, for a local release candidate.
  --allow-dirty    Build even if the working tree has uncommitted changes.
  --force          Replace an existing dist/<version>/.

Environment:
  NOTARY_PROFILE               notarytool keychain profile (default: decocereus-notary).
  SPARKLE_KEY_ACCOUNT          Keychain account of the Sparkle EdDSA key (default: thatthing).
  THATTHING_CODESIGN_IDENTITY  Developer ID Application identity to sign with.
EOF
}

SKIP_NOTARIZE=0
ALLOW_DIRTY=0
FORCE=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-notarize) SKIP_NOTARIZE=1 ;;
        --allow-dirty) ALLOW_DIRTY=1 ;;
        --force) FORCE=1 ;;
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
GITHUB_REPO="decocereus/thatthing"
NOTARY_PROFILE="${NOTARY_PROFILE:-decocereus-notary}"
SPARKLE_KEY_ACCOUNT="${SPARKLE_KEY_ACCOUNT:-thatthing}"

version_value() {
    sed -n "s/^$1=//p" "$MAC_DIR/version.env" | tail -n 1
}
VERSION="$(version_value THING_VERSION)"
BUILD="$(version_value THING_BUILD)"
TAG="v$VERSION"
NOTES="$ROOT_DIR/docs/release-notes/$VERSION.md"
OUT="$ROOT_DIR/dist/$VERSION"
APP="$OUT/That Thing.app"
ZIP="$OUT/ThatThing-$VERSION.zip"
DMG="$OUT/ThatThing-$VERSION.dmg"

step() { echo "==> $*"; }
fail() {
    echo "error: $*" >&2
    exit 1
}

test -f "$NOTES" || fail "write the release notes first: docs/release-notes/$VERSION.md"
if git -C "$ROOT_DIR" rev-parse --git-dir >/dev/null 2>&1; then
    COMMIT="$(git -C "$ROOT_DIR" rev-parse HEAD)"
    if [[ -n "$(git -C "$ROOT_DIR" status --porcelain)" ]]; then
        [[ "$ALLOW_DIRTY" == 1 ]] || fail "the working tree has uncommitted changes; commit them or pass --allow-dirty"
        COMMIT="$COMMIT (dirty)"
    fi
else
    COMMIT="unknown (not a git checkout)"
fi
if [[ -e "$OUT" ]]; then
    [[ "$FORCE" == 1 ]] || fail "$OUT already exists; pass --force to replace it"
    rm -rf "$OUT"
fi
mkdir -p "$OUT"

step "Building That Thing $VERSION ($BUILD)"
THATTHING_APP_OUTPUT="$APP" "$ROOT_DIR/scripts/build-macos-app.sh" --release

SPARKLE_BIN="$MAC_DIR/.build/artifacts/sparkle/Sparkle/bin"
test -x "$SPARKLE_BIN/generate_appcast" || fail "Sparkle tools are missing from $SPARKLE_BIN"
PLIST="$APP/Contents/Info.plist"
APP_KEY="$(/usr/libexec/PlistBuddy -c 'Print :SUPublicEDKey' "$PLIST")"
KEYCHAIN_KEY="$("$SPARKLE_BIN/generate_keys" --account "$SPARKLE_KEY_ACCOUNT" -p 2>/dev/null || true)"
[[ "$KEYCHAIN_KEY" == "$APP_KEY" ]] ||
    fail "the Keychain's Sparkle key for account '$SPARKLE_KEY_ACCOUNT' does not match SUPublicEDKey in the app; see docs/releasing.md"
[[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$PLIST")" == "$VERSION" ]] || fail "built app has the wrong version"

step "Checking signatures"
codesign --verify --deep --strict --verbose=2 "$APP"
SIGNATURE="$(codesign -dvv "$APP" 2>&1)"
for expected in '^Authority=Developer ID Application: ' '^Timestamp=' '^CodeDirectory .*(runtime)'; do
    grep -Eq "$expected" <<<"$SIGNATURE" || fail "the app signature lacks '$expected' (Developer ID, secure timestamp, hardened runtime)"
done
grep -q 'com.apple.security.automation.apple-events' <<<"$(codesign -d --entitlements - --xml "$APP" 2>/dev/null)" ||
    fail "the app is missing the Apple Events entitlement"

notarize() {
    xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" --wait --timeout 1h
}

zip_app() {
    rm -f "$ZIP"
    ditto -c -k --sequesterRsrc --keepParent "$APP" "$ZIP"
}

zip_app
if [[ "$SKIP_NOTARIZE" == 1 ]]; then
    step "Skipping notarization (--skip-notarize). Do not publish this build."
else
    xcrun notarytool history --keychain-profile "$NOTARY_PROFILE" >/dev/null ||
        fail "notarytool profile '$NOTARY_PROFILE' is not set up; see docs/releasing.md"
    step "Notarizing the app"
    notarize "$ZIP"
    xcrun stapler staple "$APP"
    xcrun stapler validate "$APP"
    zip_app
fi

step "Building the disk image"
DMG_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/thatthing-dmg.XXXXXX")"
trap 'rm -rf "$DMG_ROOT"' EXIT
ditto "$APP" "$DMG_ROOT/That Thing.app"
ln -s /Applications "$DMG_ROOT/Applications"
hdiutil create -quiet -volname "That Thing" -srcfolder "$DMG_ROOT" -fs HFS+ -format UDZO -ov "$DMG"
SIGN_IDENTITY="$(sed -n 's/^Authority=\(Developer ID Application: .*\)$/\1/p' <<<"$SIGNATURE" | head -n 1)"
codesign --force --sign "$SIGN_IDENTITY" --timestamp "$DMG"
if [[ "$SKIP_NOTARIZE" == 0 ]]; then
    step "Notarizing the disk image"
    notarize "$DMG"
    xcrun stapler staple "$DMG"
    xcrun stapler validate "$DMG"
fi

step "Writing the appcast"
FEED_DIR="$OUT/feed"
mkdir -p "$FEED_DIR"
cp "$ZIP" "$FEED_DIR/"
cp "$NOTES" "$FEED_DIR/ThatThing-$VERSION.md"
cp "$NOTES" "$OUT/release-notes.md"
"$SPARKLE_BIN/generate_appcast" \
    --account "$SPARKLE_KEY_ACCOUNT" \
    --download-url-prefix "https://github.com/$GITHUB_REPO/releases/download/$TAG/" \
    --embed-release-notes \
    --link "https://thatthing.app" \
    -o "$OUT/appcast.xml" \
    "$FEED_DIR"
rm -rf "$FEED_DIR"
grep -q 'sparkle:edSignature=' "$OUT/appcast.xml" || fail "the appcast has no EdDSA signature"
grep -q "<sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>" "$OUT/appcast.xml" ||
    fail "the appcast does not say macOS 14.0 is the minimum"

if [[ "$SKIP_NOTARIZE" == 0 ]]; then
    step "Checking Gatekeeper"
    spctl --assess --type execute --verbose=2 "$APP"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$DMG"
fi

cat >"$OUT/BUILD_INFO" <<EOF
version=$VERSION
build=$BUILD
commit=$COMMIT
notarized=$([[ "$SKIP_NOTARIZE" == 1 ]] && echo no || echo yes)
built=$(date -u +%Y-%m-%dT%H:%M:%SZ)
EOF

# thatthing.app/download points at releases/latest/download/ThatThing.dmg, so every release
# also carries an unversioned copy of the disk image.
cp -p "$DMG" "$OUT/ThatThing.dmg"

step "Done: $OUT"
ls -lh "$OUT"
if [[ "$SKIP_NOTARIZE" == 1 ]]; then
    echo "This build is not notarized. Rerun without --skip-notarize before publishing."
else
    cat <<EOF

Publish with:
  git tag $TAG && git push origin $TAG
  gh release create $TAG --repo $GITHUB_REPO --title "That Thing $VERSION" --notes-file "$OUT/release-notes.md" \\
    "$ZIP" "$DMG" "$OUT/ThatThing.dmg" "$OUT/appcast.xml"
EOF
fi

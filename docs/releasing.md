# Releasing That Thing for Mac

That Thing updates itself with [Sparkle 2](https://sparkle-project.org). The app reads its feed from `https://thatthing.app/appcast.xml`. The website redirects that address to `appcast.xml` on the latest GitHub release of `decocereus/thatthing`, so publishing a release is what ships an update.

Each release has three files:

- `ThatThing-<version>.zip` is the update Sparkle downloads.
- `ThatThing-<version>.dmg` is the download for first installs.
- `appcast.xml` is the Sparkle feed. It points at the zip on the release for tag `v<version>`, and it carries EdDSA signatures for the zip and for the feed itself.

The version lives in `apps/macos/version.env`. `THING_VERSION` becomes `CFBundleShortVersionString` and the tag. `THING_BUILD` becomes `CFBundleVersion`. Sparkle compares `CFBundleVersion`, so it must go up by at least one in every release.

The `thing` engine keeps its own version in `Cargo.toml`. Settings › About shows both.

GitHub serves release files only from a public repository to people who are not signed in. Until `decocereus/thatthing` is public, Sparkle cannot download the feed or the update.

## First-time setup

You need these on the Mac that cuts releases:

1. The `Developer ID Application: Amartya Singh (FLKT9MQCZ6)` certificate and its private key in the login Keychain. Check with `security find-identity -v -p codesigning`.
2. `cloudflared` from Homebrew (`brew install cloudflared`). The app bundles it.
3. A notarytool profile named `thatthing-notary`. Create it once with an app-specific password from appleid.apple.com:

   ```sh
   xcrun notarytool store-credentials thatthing-notary --apple-id <apple-id-email> --team-id FLKT9MQCZ6
   ```

   An App Store Connect API key works too: pass `--key <AuthKey.p8> --key-id <id> --issuer <issuer-uuid>` instead of `--apple-id`.
4. The Sparkle signing key in the login Keychain, under the account `thatthing`.

### The Sparkle signing key

The key was generated with `generate_keys --account thatthing`. The private key exists only in the login Keychain of the Mac it was made on. The public key is `SUPublicEDKey` in `scripts/build-macos-app.sh`:

```
P6k2QXSkqJHw+4aKsRWnFz+KYqAisr79cLDt+Ql97HU=
```

Sparkle's tools are in `apps/macos/.build/artifacts/sparkle/Sparkle/bin/` after any `swift build` in `apps/macos`. Print the public key with:

```sh
apps/macos/.build/artifacts/sparkle/Sparkle/bin/generate_keys --account thatthing -p
```

Back up the private key now. If it is lost, installed copies of That Thing can no longer update and every user has to download the next version by hand. To back it up, export it to an encrypted disk image or a USB drive that only you hold, store the file's contents in your password manager, and delete the exported file:

```sh
apps/macos/.build/artifacts/sparkle/Sparkle/bin/generate_keys --account thatthing -x "/Volumes/<encrypted volume>/thatthing-sparkle-key"
```

To use the key on another Mac, import the file there with `generate_keys --account thatthing -f <file>`, then delete the file.

Never commit the private key, paste it into an issue, or store it in CI variables in plain text. The release script refuses to run if the Keychain key does not match `SUPublicEDKey`.

## Cutting a release

1. Set the new version in `apps/macos/version.env` and raise `THING_BUILD` by one.
2. Write `docs/release-notes/<version>.md`. Sparkle shows it in the update window, and the GitHub release uses it too.
3. Commit both changes.
4. Run the release script from a clean checkout:

   ```sh
   ./scripts/release-macos.sh
   ```

The script builds the app with `scripts/build-macos-app.sh --release`, signs it, notarizes and staples it, and writes `dist/<version>/`:

- `That Thing.app`
- `ThatThing-<version>.zip`
- `ThatThing-<version>.dmg`
- `appcast.xml`
- `release-notes.md`
- `BUILD_INFO`, which records the commit and whether the build is notarized.

It stops if the tree has uncommitted changes (`--allow-dirty` overrides this), if `dist/<version>/` exists (`--force` replaces it), or if a signature, the notarization or the Gatekeeper check fails.

`--skip-notarize` makes a local release candidate without notarization. Never publish one. Rerun the script without the flag to make the build you publish.

### Testing a release candidate

Set `THATTHING_UPDATE_FEED_URL` to point an installed build at a local feed. Sparkle still checks the feed and the update against the app's `SUPublicEDKey`, so the feed must come from `generate_appcast` with the same key:

```sh
cd <folder with an appcast.xml and the zips it names> && python3 -m http.server 8765
THATTHING_UPDATE_FEED_URL=http://127.0.0.1:8765/appcast.xml "/path/to/older/That Thing.app/Contents/MacOS/That Thing"
```

Generate that local appcast with `generate_appcast --account thatthing --download-url-prefix http://127.0.0.1:8765/ <folder>`, then choose That Thing › Check for Updates….

## Publishing

1. Tag the commit the build came from and push the tag:

   ```sh
   git tag v<version> && git push origin v<version>
   ```

2. Create the GitHub release with the three files. It must be a full release, not a draft or a pre-release, so `releases/latest` points at it:

   ```sh
   gh release create v<version> --repo decocereus/thatthing --title "That Thing <version>" \
     --notes-file dist/<version>/release-notes.md \
     dist/<version>/ThatThing-<version>.zip dist/<version>/ThatThing-<version>.dmg \
     dist/<version>/ThatThing.dmg dist/<version>/appcast.xml
   ```

   The release script writes the unversioned `ThatThing.dmg` copy. It is what `thatthing.app/download` points at, through `releases/latest/download/`.

3. The first time, deploy the website so `apps/web/vercel.json` adds the `/appcast.xml` and `/download` redirects. Later releases need no website change.
4. Check that the feed resolves and names the new version:

   ```sh
   curl -sL https://thatthing.app/appcast.xml | grep -E 'sparkle:(shortVersionString|version)>'
   ```

5. Point the website's download button at `https://github.com/decocereus/thatthing/releases/latest/download/ThatThing-<version>.dmg`, or at the release page.

## Installs from before the rename

The app had another name and the bundle id of the published 0.1.0 before 0.2.0. Sparkle does not cross a bundle id change, so 0.1.0 cannot update to 0.2.0 by itself: those installs are replaced by hand, as the 0.2.0 release notes say.

The new build migrates the rest on first start. `crates/core/src/legacy.rs` moves the default vault and renames the files inside any vault before the daemon, the CLI, the MCP server or the tunnel helper opens it. It then repoints agent MCP configs and the Claude Code hook, and moves the sync token when sync is on. `apps/macos/Sources/ThatThingMac/LegacyInstall.swift` copies the old preferences once. Those two files and their tests are the only places that keep the old names. Delete them once no install from before 0.2.0 is left.

## Rollback

Sparkle never installs an older build over a newer one, so a release cannot be undone on Macs that already installed it. Fix forward: ship a new version with a higher `THING_BUILD`.

To stop a bad release from reaching more people while you prepare the fix, take it off `latest`. The redirect then serves the previous release's appcast, which offers nothing newer than what most people have:

```sh
gh release edit v<bad-version> --repo decocereus/thatthing --prerelease
gh release edit v<previous-version> --repo decocereus/thatthing --latest
```

If the bad build cannot start or cannot update, its users have to download the fixed DMG by hand. Say so in the release notes of the fix.

# That Thing for iPhone

A capture companion: save links, text and images with a note on why they matter, from the app or from any app's share sheet. Captures wait in a durable queue on the phone. If you turn on Mac sync, each one is written as a file into a folder you pick (for example in iCloud Drive), and That Thing on the Mac imports it.

## Layout

| Path | What |
| --- | --- |
| `project.yml` | XcodeGen spec. `ThatThingCapture.xcodeproj` is generated from it and checked in. |
| `ThatThingCapture/` | The app: composer, waiting list, Mac sync settings, background refresh. |
| `ThatThingShare/` | Share extension for URLs, text and images. |
| `ThatThingCaptureKit/` | Swift package shared by both targets: file format, queue, dedup, folder export, image normalisation, share-sheet parsing. Builds and tests on macOS too. |

The app and the extension share the queue through the App Group `group.app.thatthing.capture`.

## Build and test

```sh
cd apps/ios

# Unit tests (runs on the Mac host; no simulator needed)
xcrun swift test --package-path ThatThingCaptureKit

# Unsigned simulator build of the app and the extension
xcodebuild -project ThatThingCapture.xcodeproj -scheme ThatThingCapture \
  -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath /tmp/thatthing-ios-dd CODE_SIGNING_ALLOWED=NO build

# After editing project.yml
xcodegen generate
```

## Running on a device

1. Open `ThatThingCapture.xcodeproj`, pick your team under Signing & Capabilities for both the `ThatThingCapture` and `ThatThingShare` targets.
2. If `app.thatthing.capture` is taken in your account, change both bundle ids (the extension's must stay prefixed by the app's) and the App Group id in `project.yml`, both `.entitlements` files and `AppGroup.identifier` in `ThatThingCaptureKit/Sources/ThatThingCaptureKit/CaptureQueue.swift`, then regenerate.
3. Run. The share sheet shows That Thing under the app row (you may have to tap More and enable it once).
4. To send captures to the Mac: tap the laptop icon, turn on **Send captures to a folder**, and pick a folder your Mac can see, such as `iCloud Drive/That Thing Inbox`. On the Mac, select the same folder in Settings → Sync and devices → iPhone imports.

## Privacy

Mac sync is off by default, and captures never leave the phone until you turn it on. The files are plain JSON. They are protected only by whoever stores the folder (your iCloud account, for iCloud Drive), not by That Thing's end-to-end encrypted sync. Anyone or any app with access to that folder can read them. The in-app settings screen says this before the folder is picked.

## Handoff format, version 1

One file per capture, named `<id>.thatthingcapture`, UTF-8 JSON with camelCase keys:

```json
{
  "version": 1,
  "id": "6F1C2B8E-1D7A-4B57-9C55-3E0F5C2A9B10",
  "createdAt": "2026-12-11T14:40:00Z",
  "content": "A talk on local-first sync",
  "intent": "Compare with our merge rules",
  "sourceURL": "https://example.com/talk",
  "imagePNGBase64": "iVBORw0KGgo..."
}
```

| Key | Type | Notes |
| --- | --- | --- |
| `version` | int | Always `1`. Reject anything else. |
| `id` | string | Uppercase UUID. Equals the file name stem. Stable across retries. |
| `createdAt` | string | ISO 8601 / RFC 3339. The phone writes UTC without fractional seconds; accept fractional seconds too. |
| `content` | string | Text the user wrote or shared. For a bare shared link it is the URL itself. May be empty when there is an image. |
| `intent` | string | Why it matters. May be empty. |
| `sourceURL` | string, optional | http(s) link. Absent when there is none. |
| `imagePNGBase64` | string, optional | Standard base64 PNG, upright, at most 2048 px on the long edge and about 6 MB. |

A valid capture has at least one of non-empty `content`, `sourceURL` or `imagePNGBase64`. `CaptureEnvelope.decode` in the kit applies exactly these rules.

### Rules for the Mac importer

- Only read names ending in `.thatthingcapture` that do not start with `.`. The phone stages each write as `.<id>.thatthingcapture.partial` and renames it into place, so a visible file is always complete. Skip iCloud placeholders (`.<name>.icloud`) until they download.
- Treat `id` as the idempotency key: importing the same id twice must not create two captures. The phone may rewrite a file with the same id after a retry; the content is identical.
- The Mac keeps local receipts under .thatthing/mobile-receipts and leaves originals in the folder. You can delete those files after verifying the imports. The app checks once a minute while open.
- Leave files that fail to parse in place (or move them aside) and log them; don't delete them.

## Queue and dedup

- Each capture is one file in `<App Group>/CaptureQueue/pending/`, written atomically, so a crash or a killed extension never leaves a half-written entry. Files that fail to decode move to `quarantine/` instead of being dropped.
- The app and extension take an exclusive `flock` on `CaptureQueue/.lock` while changing the queue.
- Dedup uses a fingerprint of the payload (trimmed content, normalised URL, image bytes), ignoring id, time and intent:
  - Same payload still waiting: dropped, or, if the new intent is different and non-empty, it replaces the waiting one under a new id.
  - Same payload delivered within the last 24 h with the same or an empty intent: dropped. A new intent counts as new information and is queued.
  - The last 500 deliveries from the last 7 days are remembered in `delivered.json`.
- Delivery runs when the app becomes active, on pull to refresh, after each save, in a background app refresh task, and opportunistically from the share extension. Failed captures stay queued.

## Limitations

- Delivery from the share extension depends on iOS letting the extension resolve the folder bookmark the app created. If it can't, the capture stays queued until the app next runs.
- Background refresh timing is up to iOS. Opening the app is the reliable way to flush.
- The Mac checks run the shared kit tests. Build the app and extension separately with the command above.

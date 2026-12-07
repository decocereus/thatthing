# macOS app window and HUD

The native macOS SwiftUI + AppKit app (`EngramMac`) presents a 3-column Reader & Inspector dashboard (sidebar, capture stream, detail reader), a menu bar item, and floating glass HUD panels for Quick Capture (`⌥⌘E`) and Instant Recall (`⌥⌘K`), all connected to the isolated daemon when launched with `ENGRAM_DAEMON_URL`.

## Sub-features

- `macos-isolated-connect` launches `EngramMac` pointed at the isolated daemon (`ENGRAM_DAEMON_URL` + `ENGRAM_BIN`) without spawning a second daemon or touching `~/Engram`.
- `macos-dashboard-3col` renders the 3-column window (`Engram`) showing sidebar counts, `Daemon running` status, the capture stream, and the full detail reader.
- `macos-hud-capture` opens the floating Quick Capture HUD (`File -> Quick Capture` / `Capture` button / `⌥⌘E`), lets the user type intent and save, and updates the vault and dashboard stream.
- `macos-hud-recall` opens or toggles to the floating Instant Recall HUD (`File -> Instant Recall` / `Tab` / `⌥⌘K`), searches captures, and previews results.
- `macos-window-proof` captures live window screenshots for both the main dashboard window (`--main`) and the floating HUD panel (`--floating`) via `scripts/window-screenshot.sh` (`screencapture -l <wid> -o`).

## How to get to it (user POV)

- Open `Engram.app` (or run `apps/macos/.build/debug/EngramMac` with `ENGRAM_DAEMON_URL` during verification) to show the main `Engram` 3-column window.
- Press `⌥⌘E` globally, click `Capture` in the dashboard header, or choose `File -> Quick Capture` / menu bar `Quick Capture` to open the Quick Capture HUD.
- Press `⌥⌘K` globally, press `Tab` inside the HUD, or choose `File -> Instant Recall` / menu bar `Instant Recall` to open the Instant Recall HUD.
- Press `⌘F` (`Edit -> Find`) to focus the stream search field, or click sidebar items (`All Captures`, `Pinned`, `Inbox`, `Archived`, `Types`, `Spaces`, `Connect Agents`, `Sync & Vault`).

## Driving it with launch.sh --with-macos, AppleScript, and window-screenshot.sh

Preconditions:

- Running inside an interactive macOS GUI session with Screen Recording permission granted to the terminal/agent host (required by `screencapture -l <wid> -o` to capture window contents rather than a blank frame).
- For menu clicking via System Events / synthetic keystrokes, macOS Accessibility permission is granted to the terminal/agent host. If Accessibility is denied, report the unmet precondition explicitly rather than faking a pass.
- Launch an isolated daemon + `EngramMac` together:
  ```bash
  STATE_JSON="$(.agents/skills/verify-engram/scripts/launch.sh --with-macos)"
  STATE_FILE="$(printf '%s' "$STATE_JSON" | jq -r '.state_file')"
  .agents/skills/verify-engram/scripts/doctor.sh "$STATE_FILE"
  ```
- Load `$DAEMON_URL`, `$VAULT_DIR`, `$EVIDENCE_DIR`, and `$MACOS_PID` from `$STATE_FILE`, and create `mkdir -p "$EVIDENCE_DIR/macos-ui"`.

- **Seed visible captures into the isolated daemon.** Post two distinct captures (one pinned) to `$DAEMON_URL/api/capture` with `skip_enrich: true`, then wait for the app's poll cycle (or trigger `View -> Refresh` / `⌘R`). Confirm `GET "$DAEMON_URL/api/status"` reports `"capture_count": 2`.
- **Verify single-daemon isolation.** Check `lsof -nP -iTCP:47821 -sTCP:LISTEN` (if the user's own daemon was running, its PID must be unchanged) and verify `doctor.sh` reports `EngramMac PID $MACOS_PID is alive` and the isolated daemon port is owned by `daemon_pid`.
- **Capture main dashboard window screenshot.** Run:
  ```bash
  .agents/skills/verify-engram/scripts/window-screenshot.sh \
    "$MACOS_PID" "$EVIDENCE_DIR/macos-ui/dashboard.png" --main
  ```
  Inspect `$EVIDENCE_DIR/macos-ui/dashboard.png`: the `Engram` 3-column window is visible, shows `Daemon running` with the workspace version in the bottom-left sidebar, lists the 2 seeded captures in the middle stream, and does NOT show captures from `~/Engram`.
- **Open Quick Capture HUD via menu bar and screenshot it.** Trigger `File -> Quick Capture` on the specific `$MACOS_PID` via System Events:
  ```bash
  osascript -e "tell application \"System Events\" to tell (first process whose unix id is ${MACOS_PID})
    set frontmost to true
    click menu item \"Quick Capture\" of menu \"File\" of menu bar 1
  end tell"
  sleep 0.5
  .agents/skills/verify-engram/scripts/window-screenshot.sh \
    "$MACOS_PID" "$EVIDENCE_DIR/macos-ui/hud-capture.png" --floating
  ```
  Inspect `$EVIDENCE_DIR/macos-ui/hud-capture.png`: the floating rounded HUD panel appears with the `Capture` segment active, the `Why save this? When should your agents surface it?` intent field, space selector pill, and `Save` button.
- **Toggle HUD to Instant Recall and screenshot it.** Send `Tab` (or click `File -> Instant Recall`) while the HUD is open:
  ```bash
  osascript -e "tell application \"System Events\" to tell (first process whose unix id is ${MACOS_PID})
    click menu item \"Instant Recall\" of menu \"File\" of menu bar 1
  end tell"
  sleep 0.5
  .agents/skills/verify-engram/scripts/window-screenshot.sh \
    "$MACOS_PID" "$EVIDENCE_DIR/macos-ui/hud-recall.png" --floating
  ```
  Inspect `$EVIDENCE_DIR/macos-ui/hud-recall.png`: the `Recall` segment is active, the search field `Search your Second Brain by intent, topic, or URL...` appears, and seeded captures are listed under `RECENT` with the right-hand preview pane populated.
- **Dismiss HUD cleanly.** Send Escape (`osascript -e 'tell application "System Events" to key code 53'`) and confirm the floating panel disappears (running `window-screenshot.sh ... --floating` now exits non-zero because no floating window is on screen).

## Gotchas

- Never launch `EngramMac` without `ENGRAM_DAEMON_URL` already healthy — otherwise `DaemonClient.ensureDaemonRunning()` falls back to `http://127.0.0.1:47821` and either attaches to the user's real daemon or spawns a new daemon against `~/Engram`.
- If a user's real `Engram.app` is already running, it owns the global Carbon hotkeys (`⌥⌘E`, `⌥⌘K`). Trigger the test instance's HUD through its own `File` menu (`first process whose unix id is $MACOS_PID`) instead of global hotkeys so you don't open the user's real app!
- Do not drive `EngramMac` by process name (`process "EngramMac"`) in AppleScript when another instance may be open; always target `first process whose unix id is ${MACOS_PID}`.
- The floating HUD panel (`CaptureFloatingPanel`) dismisses on `NSWindow.didResignKeyNotification` (whenever focus moves away). Take `--floating` screenshots immediately without activating another app first.
- `EngramMac` polls `/api/status` every 8 seconds; after seeding via HTTP, trigger `View -> Refresh` (`⌘R`) or wait 9s before screenshotting so counts and cards are up to date.

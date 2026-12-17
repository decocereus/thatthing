# macOS app window and HUD

The native macOS SwiftUI + AppKit app (`ThatThingMac`) implements the Graphite Quiet interface: a main window with **Ask**, **Brain** (3D point cloud + auto-grouping), and **Library** (with `ItemCard` detail reader and prominent source/video button), a floating **Quick Capture** HUD with live `/api/classify/preview`, **Settings** (including MCP connect/disconnect, T3 Code MCP URL, Decisions provider, and Keychain sync), and **5-step Onboarding**.

## Sub-features

- `macos-swift-tests` runs `./scripts/check.sh --macos` (`swiftlint --strict`, `scripts/lint-macos.py`, and `cd apps/macos && xcrun swift test`) covering Markdown block/table/citation parsing, OCR title cleaning, protocol decoding, diagnostic log rotation, Quick Capture draft/auto-context lifecycle, `ContextGrabber` parsing/visibility rules, and headless SwiftUI rendering.
- `macos-ui-snapshots` runs `.agents/skills/verify-thatthing/scripts/render-ui-snapshots.sh "$EVIDENCE_DIR/macos-ui/snapshots" --rebuild` to produce 2x Retina offscreen PNGs of Quick Capture (YouTube dark/light, loading skeleton, screenshot + quote, Save & Ask) and the General and Capture settings panes without requiring Desktop 3 to be on-screen.
- `macos-isolated-connect` launches `ThatThingMac` pointed at the isolated daemon (`THATTHING_DAEMON_URL` + `THATTHING_BIN`), isolated on Desktop 3 (`THATTHING_DEV_SPACE`) with logs redirected to `THATTHING_LOG_DIR` and Keychain redirected via `THATTHING_KEYCHAIN_BACKEND`.
- `macos-surfaces-dev-hooks` opens Ask/Brain/Library (`THATTHING_START_TAB`), Settings panes (`THATTHING_DEV_SETTINGS`), Quick Capture (`THATTHING_DEV_CAPTURE=1`), and Onboarding (`THATTHING_DEV_ONBOARDING=0..5`) without touching the user's active desktop.
- `macos-diagnostics` verifies `THATTHING_LOG_DIR/app.jsonl` records `app_launched` and no unexpected `http_error` / `daemon_spawn_failed` entries.

## How to get to it (user POV)

- Open `/Applications/That Thing.app` to launch the main window (`Ask`, `Brain`, `Library`) and menu bar item.
- Close the last regular window with the red button or `⌘W`. By default the Dock icon disappears. Choose `Open That Thing` in the menu bar to bring it back. Quick Capture and Recall leave it hidden. Enable `Settings -> General -> Keep in Dock after closing all windows` to keep it visible.
- Press the configured Capture shortcut (`⌥Space`, fallback `⌥⌘E`) or `File -> Capture` (`⌘N`) to open Quick Capture.
- Press `⌥⌘K` to jump to Ask, or `⌘,` to open Settings (`General`, `Capture`, `Agents`, `Sync and devices`, `Vault`, `Updates`, `About`).
- Click `Settings -> About -> Show logs` to open `~/Library/Logs/ThatThing/` (`daemon.log` and `app.jsonl`).

## Driving it with swift test, launch.sh --with-macos, and dev hooks

Preconditions:

- Run macOS lint, invariants, and Swift unit/headless UI tests first:
  ```bash
  ./scripts/check.sh --macos
  ```
- Render and visually inspect offscreen 2x UI snapshots (guaranteed to work even when Desktop 3 is offscreen):
  ```bash
  .agents/skills/verify-thatthing/scripts/render-ui-snapshots.sh "$EVIDENCE_DIR/macos-ui/snapshots" --rebuild
  ```
  Open the rendered PNGs and verify typography, contrast (dark & light), truncation, and visible remove (`×`) affordances on attachment cards.
- Launch an isolated daemon + `ThatThingMac` on Desktop 3:
  ```bash
  STATE_JSON="$(THATTHING_START_TAB=library .agents/skills/verify-thatthing/scripts/launch.sh --with-macos)"
  STATE_FILE="$(printf '%s' "$STATE_JSON" | jq -r '.state_file')"
  .agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"
  ```
- Load `$DAEMON_URL`, `$VAULT_DIR`, `$EVIDENCE_DIR`, `$MACOS_PID`, and `$RUN_DIR` from `$STATE_FILE`.

- **Seed captures and verify daemon isolation.** Post captures to `$DAEMON_URL/api/capture` (`skip_enrich: true`), confirm `GET "$DAEMON_URL/api/status"` reflects the count, and verify port `47821` (if running) still belongs to the user's untouched daemon.
- **Verify app stability and diagnostic log output.** Check `kill -0 "$MACOS_PID"`, inspect `$RUN_DIR/macos.log` (empty / no fatal logs), and inspect `$RUN_DIR/logs/app.jsonl` confirming `"event":"app_launched"` and zero unexpected `"level":"error"` lines. Save copies to `$EVIDENCE_DIR/macos-ui/`.
- **Verify specific surfaces when editing UI.** Pass `THATTHING_DEV_SETTINGS=agents`, `THATTHING_DEV_CAPTURE=1`, or `THATTHING_DEV_ONBOARDING=4` alongside `launch.sh --with-macos` (always keeping `THATTHING_DEV_SPACE` set so the user's desktop stays undisturbed).
- **Capture window screenshots when Desktop 3 is on-screen.** Run `scripts/window-screenshot.sh "$MACOS_PID" "$EVIDENCE_DIR/macos-ui/window.png" --main` (note: CoreGraphics returns no on-screen window when Desktop 3 is offscreen; report that precondition honestly instead of switching the user's active desktop).

## Gotchas

- Never launch `ThatThingMac` in tests without `THATTHING_DEV_SPACE`, `THATTHING_DAEMON_URL`, `THATTHING_LOG_DIR`, and `THATTHING_KEYCHAIN_BACKEND` — otherwise it can pop windows onto the user's active desktop, attach to port `47821` / `~/ThatThing`, or write to `~/Library/Logs/ThatThing/` and the real Keychain.
- `DevSpace` (`THATTHING_DEV_SPACE`) intentionally disables Dock icon, menu bar item, global hotkeys, and `NSApp.activate` so automated runs never steal focus.
- Check the Dock policy with `testDockFollowsLastWindowAndRespectsPreferenceAndDevSpace` and inspect the switch in `settings-general-light.png`. An isolated launch cannot show the live Dock transition.
- Always run `.agents/skills/verify-thatthing/scripts/cleanup.sh "$STATE_FILE"` at the end so the test `ThatThingMac` and daemon PIDs are stopped and `/tmp/thatthing-verify-run-*` is deleted while `$EVIDENCE_DIR` is preserved.

# That Thing Agent Engineering & Verification Guide

That Thing is a local-first Second Brain: Rust workspace (`crates/` — CLI, daemon HTTP API, SQLite/FTS5/embeddings index, MCP server, E2EE sync server) + native macOS SwiftUI/AppKit app (`apps/macos`) + marketing site (`apps/web`).

## Hard Isolation Rules

A live user `thing daemon` (port `47821`, vault `~/ThatThing`) and `/Applications/That Thing.app` may be running on this Mac.
- **NEVER** touch `~/ThatThing`, `~/Library/Logs/ThatThing`, the real macOS Keychain (service `app.thatthing.sync`), the app's preferences (`app.thatthing.mac`), port `47821` or `47890`, `/Applications/That Thing.app`, or the user's active Desktop Space during automated checks.
- Until the user's install has been migrated, the same applies to its pre-rename vault folder, log folder, Keychain service and preferences domain. Their names are the `LEGACY_*` constants in `crates/core/src/legacy.rs` and `apps/macos/Sources/ThatThingMac/LegacyInstall.swift`. Never run a `thing` binary or the app against the real `HOME`: the first run moves the old vault and rewrites agent configs.
- **NEVER** touch the user's real agent configs (`~/.claude*`, `~/.codex`, `~/.config/opencode`, `~/.gemini`, `~/.cursor`, `~/.codeium`, `~/Library/Application Support/Claude`). Run every test, migration and `thing connect` with `HOME` set to a temporary folder.
- Run Rust tests with `THATTHING_KEYCHAIN_BACKEND=none` (or `file:<tmp>`) and build the app with `THATTHING_CODESIGN_IDENTITY=-`, so the user never sees a Keychain prompt.
- **NEVER** run `pkill` or `killall`. Track exact spawned PIDs (use `.agents/skills/verify-thatthing/scripts/launch.sh` + `cleanup.sh`).

## Default Verification Loop (Run Before Finishing)

Every change must be verified before reporting done:

1. **Automated lint, invariants, and tests:**
   - macOS changes (`apps/macos/`): `./scripts/check.sh --macos` (runs `swiftlint --strict`, `scripts/lint-macos.py`, and `xcrun swift test`).
   - Rust changes (`crates/`): `./scripts/check.sh --rust` (runs `THATTHING_KEYCHAIN_BACKEND=none cargo test --workspace --all-targets`).
   - Both / unsure: `./scripts/check.sh --all` (adds every formatter check and linter).
   - Run `./scripts/check.sh --fmt` before committing. It applies rustfmt, swift-format, Prettier, Ruff and shfmt. `./scripts/check.sh --lint` checks formatting plus clippy, swift-format lint, `astro check`, Ruff, ShellCheck and actionlint. `.github/workflows/ci.yml` runs only the website and scripts checks on every pull request, and each job must finish within 60 seconds.
   - **Before creating a PR, run `./scripts/check.sh --all` locally and confirm it passes.** CI does not run the Rust, macOS or TLA+ checks (rustfmt, clippy, Rust tests, swift-format, SwiftLint, Swift tests, the sync model), because they are slow and macOS runners cost 10x on this private repo.
   - The pre-push hook `scripts/pre-push` enforces this. It runs `./scripts/check.sh --all`, and the TLA+ sync model when sync code changed. Install it with `ln -s ../../scripts/pre-push .git/hooks/pre-push`. It refuses to push with uncommitted changes or a ref other than `HEAD`, because the checks run on the working tree.
2. **Visual & live verification for macOS UI / capture changes:**
   - Render offscreen 2x Retina PNGs with `.agents/skills/verify-thatthing/scripts/render-ui-snapshots.sh /tmp/thatthing-verify-evidence/<run>/snapshots --rebuild` and **visually inspect the rendered PNGs** (`read_file`). Never skip visual inspection just because Desktop 3 is offscreen.
   - Verify live launch + diagnostics against an isolated daemon via `.agents/skills/verify-thatthing/scripts/launch.sh --with-macos`, `doctor.sh`, and `cleanup.sh` (see `.agents/skills/verify-thatthing/features/macos-app-window-and-hud.md`).
3. **Live verification for daemon / CLI / MCP / sync changes:**
   - Follow `.agents/skills/verify-thatthing/SKILL.md` and the matching recipe under `.agents/skills/verify-thatthing/features/`.
   - Any change to `crates/sync/src/lib.rs`, `crates/server/src/lib.rs`, `crates/server/src/store.rs`, or sync types in `crates/protocol/src/lib.rs` must also run `.agents/skills/verify-thatthing-sync-formal/SKILL.md` (TLA+/TLC).

## macOS App & Quick Capture Invariants

These invariants are enforced mechanically by `apps/macos/.swiftlint.yml`, `scripts/lint-macos.py`, and `apps/macos/Tests/ThatThingMacTests/`:

- **Auto-attached context is ephemeral, never a sticky draft.** Distinguish `AttachmentOrigin.autoContext` from `.user`. Always open via `CaptureModel.prepareForOpen(with:)` and check `hasUserDraft` (not raw `hasContent`) when deciding whether to keep state across `Esc` / click-away.
- **Every attachment card must be visibly dismissable.** Link, image, and highlight cards must render an always-visible remove button (`×`) with an `.accessibilityLabel` (never keyboard-only or hidden behind hover).
- **Active context means active app only.** `ContextGrabber.capture(targetApp:)` must never silently read `NSPasteboard.general` (clipboard URLs or images). Clipboard reads belong exclusively to explicit user paste (`⌘V`).
- **OS & IPC boundaries must be bounded and observable.**
  - Any `AXUIElementCreateApplication` path must set `AXUIElementSetMessagingTimeout` (default macOS AX timeout is 6s).
  - Never sleep on the main thread in `ContextGrabber.swift`.
  - Any `NSAppleScript.executeAndReturnError` path must capture the error dictionary and log failures via `Diagnostics.log` so TCC (`-1743`) and runtime errors are visible in `app.jsonl`.
  - Accessibility URL extraction must target the active tab (focused element's outermost `AXWebArea` -> largest visible `AXWebArea` intersecting the window -> explicit browser address bar), never naive first-hit DFS over background tabs or form inputs.
- **No silent drops of context metadata.** Keep title / capture-type hints from `ContextGrabber` (`CaptureLinkCard.initialTitle`, YouTube video hint) through preview loading and save payload construction.

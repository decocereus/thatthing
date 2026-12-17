# That Thing verification map

This directory is the maintained source for verifying the user-facing behavior of That Thing. Read this index before driving the app, then follow the matching feature file as the literal recipe.

## Baseline preconditions

- Launch an isolated That Thing instance via `.agents/skills/verify-thatthing/scripts/launch.sh` (add `--with-sync` for E2EE sync or `--with-macos` for macOS UI).
- Load `STATE_FILE`, `DAEMON_URL`, `VAULT_DIR`, `EVIDENCE_DIR`, `THATTHING_BIN` (and `SYNC_URL` / `MACOS_PID` if applicable) from the `state.json` output.
- Run `.agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"` and require exit code `0` (`=== Doctor PASSED ===`).
- Never drive port `47821`, port `47890`, or `~/ThatThing`. Never drive an instance not started by this verification run.
- Always finish with `.agents/skills/verify-thatthing/scripts/cleanup.sh "$STATE_FILE"` and confirm `$EVIDENCE_DIR` still holds the proof files.

## Driving conventions

- Start every recipe from a freshly launched isolated temp vault unless its preconditions state otherwise.
- Always pass `--vault "$VAULT_DIR"` to `$THATTHING_BIN` so CLI and stdio MCP commands never fall back to `~/ThatThing`.
- Use `$DAEMON_URL` for all HTTP daemon and Streamable HTTP `/mcp` requests.
- Use `--json` on CLI commands (`status`, `capture`, `search`, `get`, `spaces`, `scan`) for stable, machine-checkable assertions.
- For deterministic URL enrichment tests, use a local ephemeral `127.0.0.1` HTML fixture server rather than public websites that rate-limit or change.
- Never mutate real user harness configs in `$HOME` (`thing connect all` / `POST /api/harnesses/register-mcp`); run harness registration tests only with an isolated temp `HOME` or assert read-only `GET /api/scan` / `setup_status`.
- Do not delete proof files under `$EVIDENCE_DIR` during cleanup.

## Proof and skip reporting

- Capture the user action and the resulting state, not only the final snapshot.
- HTTP/API proof saves request metadata and response JSON (plus status/headers when testing auth or content types) under `$EVIDENCE_DIR/<feature>/`.
- CLI proof captures the exact command, stdout, stderr, and exit code.
- Mutation proof pairs the API/CLI/MCP response with a read-only second view on disk: the Markdown file in `$VAULT_DIR/captures/`, the SQLite row in `$VAULT_DIR/.thatthing/index.sqlite`, attachment bytes in `$VAULT_DIR/attachments/`, or encrypted `ENG1` blobs on `thatthing-server`.
- MCP proof saves the full JSON-RPC request/response transcript for both Streamable HTTP and stdio transports.
- macOS UI proof captures live window screenshots with `scripts/window-screenshot.sh` (`screencapture -l <wid> -o -x`) showing window identity, daemon status, and rendered data.
- Report an unreachable path (for example, macOS Accessibility permission not granted for global hotkeys) with the attempted command and unmet precondition. Never mark a skipped entry point as verified via a different path.

## Feature entry contract

Each feature file starts with an H1 title and one paragraph describing the user-visible behavior. It then uses exactly four H2 sections in this order:

1. `Sub-features` lists short IDs with one line for each behavior.
2. `How to get to it (user POV)` lists every user entry point.
3. `Driving it with <harness>` starts with `Preconditions:` and uses labeled bullets pairing each user action with an exact command and observable result.
4. `Gotchas` lists traps that can waste or invalidate a verification run.

## Features

- [Quick capture and enrichment](./quick-capture-and-enrichment.md) covers link preview & dedup, instant async capture with concurrent mid-flight edits, background enrichment, screenshot attachment upload/serving/cleanup, manual re-enrich, external file watcher sync, and CLI capture.
- [Hybrid search and recall](./hybrid-search-and-recall.md) covers hybrid FTS5 + typo-tolerant fuzzy recall, Space/type/pinned filters, soft-archive/restore, Spaces CRUD with inbox reassignment, empty states, and CLI search.
- [MCP agent integration](./mcp-agent-integration.md) covers Streamable HTTP `/mcp` (LRU `Mcp-Session-Id` + `404` expiry) and stdio `thing mcp` (`.thatthing/daemon.url` `agent_read` SSE forwarding) JSON-RPC tools (`brain_search`, `brain_recent`, `brain_get`, `brain_list_spaces`, `brain_space_create`, `brain_space_delete`, `brain_capture`, `brain_update`, `brain_delete`, `brain_related`, `brain_link`, `brain_unlink`, `brain_graph`, `setup_status`) plus bearer token enforcement and `/api/activity` per-agent telemetry.
- [macOS app window and HUD](./macos-app-window-and-hud.md) covers `xcrun swift test`, launching the Graphite Quiet `ThatThingMac` app isolated on Desktop 3 (`THATTHING_DEV_SPACE`) against the isolated daemon, Ask / Brain / Library tabs, Quick Capture live `/api/classify/preview`, Settings (including T3 Code MCP URL and Decisions), 5-step Onboarding, and `THATTHING_LOG_DIR` diagnostics.
- [E2EE sync](./e2ee-sync.md) covers isolated `thatthing-server`, two-device vault registration, encrypted `ENG1` blob verification (zero plaintext leakage), cross-device pull & index searchability, daemon `POST /api/sync`, and concurrent offline edit conflict-copy preservation.

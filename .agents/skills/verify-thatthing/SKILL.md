---
name: verify-thatthing
description: "Drive and prove real user-facing behavior of That Thing — its local Rust daemon HTTP API, CLI, stdio and Streamable HTTP MCP server, E2EE sync server, and native macOS SwiftUI app (Dashboard, Quick Capture HUD, Instant Recall HUD) — using isolated temp vaults, ephemeral ports, and surviving proof artifacts. Use whenever verifying a fix, feature, API/MCP change, sync flow, or macOS UI change in the That Thing repository."
---

# Verify That Thing

That Thing is a local-first Second Brain with a single Rust binary (`thing`: CLI, local HTTP daemon, and stdio/HTTP MCP server), an optional E2EE sync server (`thatthing-server`), and a native macOS SwiftUI + AppKit app (`ThatThingMac`: Graphite Quiet UI with Ask, Brain 3D point cloud, Library + ItemCard, Quick Capture floating HUD with live `/api/classify/preview`, Settings, and 5-step Onboarding).

**Baseline automated checks (run before live verification):**
- `./scripts/check.sh --all` (runs macOS `swiftlint --strict`, `scripts/lint-macos.py` invariants, `cd apps/macos && xcrun swift test`, and `THATTHING_KEYCHAIN_BACKEND=none cargo test --workspace --all-targets`)
- Or scoped: `./scripts/check.sh --macos` / `./scripts/check.sh --rust`

**Primary verification surface:** the live `thing daemon` HTTP API + `thing` CLI + MCP server (stdio & Streamable HTTP `/mcp`) backed by real Markdown files and SQLite FTS5 on disk.
**Secondary surfaces:** `thatthing-server` E2EE two-device sync and the native `ThatThingMac` SwiftUI window/HUDs pointed at the isolated daemon via `THATTHING_DAEMON_URL`, isolated on Desktop 3 via `THATTHING_DEV_SPACE` and writing logs to `THATTHING_LOG_DIR`.

> **Hard isolation rule:** A live user `thing daemon` (port `47821`, vault `~/ThatThing`) and/or `/Applications/That Thing.app` may already be running on this Mac. NEVER touch `~/ThatThing`, `~/Library/Logs/ThatThing`, the real macOS Keychain (`app.thatthing.sync`), port `47821` or `47890`, or the user's active Desktop Space (nor the pre-rename install listed in `AGENTS.md`), and NEVER run `pkill` or `killall`. Every verification run uses its own disposable vault under `/tmp/thatthing-verify-run-<run-id>/vault`, `THATTHING_LOG_DIR` inside the run dir, `THATTHING_KEYCHAIN_BACKEND=file:...` or `none`, ephemeral `127.0.0.1` ports, `THATTHING_DEV_SPACE` (Desktop 3), and exact PID tracking in `state.json`.

Before driving a feature, read [`features/README.md`](./features/README.md) and open the matching feature recipe.

## Launch

Run [`scripts/launch.sh`](./scripts/launch.sh) from the repo root. It builds missing debug binaries (`cargo build -p thatthing-cli`, plus `thatthing-server` with `--with-sync` and `xcrun swift build` in `apps/macos` with `--with-macos`), initializes an empty temp vault (`thing --vault <tmp> init`), starts the daemon on a free `127.0.0.1` port, waits until **all** readiness checks pass, and writes `state.json`.

```bash
# Daemon + CLI + MCP (default)
STATE_JSON="$(.agents/skills/verify-thatthing/scripts/launch.sh)"
STATE_FILE="$(printf '%s' "$STATE_JSON" | jq -r '.state_file')"

# Include an isolated E2EE sync server (thatthing-server)
STATE_JSON="$(.agents/skills/verify-thatthing/scripts/launch.sh --with-sync)"
STATE_FILE="$(printf '%s' "$STATE_JSON" | jq -r '.state_file')"

# Include the native macOS SwiftUI app pointed at the isolated daemon
STATE_JSON="$(.agents/skills/verify-thatthing/scripts/launch.sh --with-macos)"
STATE_FILE="$(printf '%s' "$STATE_JSON" | jq -r '.state_file')"

# Force rebuild after code edits
STATE_JSON="$(.agents/skills/verify-thatthing/scripts/launch.sh --rebuild)"
```

**What "ready" means (all must hold before `launch.sh` returns 0):**
1. The daemon PID is alive and bound to its ephemeral `127.0.0.1:<port>`.
2. `GET /api/health` returns HTTP `200` with `{"ok": true}`.
3. `GET /api/status` returns HTTP `200` with a non-empty `version` and `vault_dir` matching the isolated temp vault.
4. `<vault>/.thatthing/index.sqlite` exists on disk (schema migrated and initial reindex finished).
5. When `--with-sync` is passed: `GET <sync_server_url>/health` returns `{"status":"ok","service":"thatthing-server"}`.
6. When `--with-macos` is passed: `ThatThingMac` is launched with `THATTHING_DAEMON_URL=<daemon_url>` and `THATTHING_BIN=<thing_bin>` *after* the isolated daemon is healthy, so `DaemonClient.ensureDaemonRunning()` connects to the isolated daemon instead of spawning a second daemon on `47821`.

Load convenience shell variables from `state.json` for driving:

```bash
eval "$(jq -r '
  "RUN_ID=\(.run_id|@sh)",
  "DAEMON_URL=\(.daemon_url|@sh)",
  "VAULT_DIR=\(.vault_dir|@sh)",
  "EVIDENCE_DIR=\(.evidence_dir|@sh)",
  "THATTHING_BIN=\(.thing_bin|@sh)",
  "SYNC_URL=\(.sync_server_url // "" |@sh)",
  "MACOS_PID=\(.macos_pid // "" |@sh)"
' "$STATE_FILE")"
```

## Doctor

Run [`scripts/doctor.sh`](./scripts/doctor.sh) immediately after launch and whenever anything behaves unexpectedly. It is strictly read-only.

```bash
.agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"
```

Doctor checks:
- Vault is NOT `~/ThatThing` and port is NOT `47821`.
- `daemon_pid` is alive and owns `127.0.0.1:<daemon_port>` (`lsof -nP -iTCP:<port> -sTCP:LISTEN`).
- `$THATTHING_BIN --version` and `/api/status` `.version` match `[workspace.package] version` in `Cargo.toml`.
- `GET /api/health` returns `{"ok": true}` and `GET /api/status` reports the expected `vault_dir`.
- `<vault_dir>`, `<vault_dir>/captures`, and `<evidence_dir>` exist and are writable, and `<vault_dir>/.thatthing/index.sqlite` exists.
- If `sync_server_pid` or `macos_pid` is recorded, verifies those PIDs/ports/health too.

Do not drive an instance if `doctor.sh` fails.

## Drive

### 1. Local Daemon HTTP API (`curl`)

All local API routes require `Host` to be `127.0.0.1`, `localhost`, or `[::1]` (`require_localhost_host`). Use `$DAEMON_URL`:

```bash
# Preview URL metadata + duplicate check + suggested space
curl -fsS -X POST "$DAEMON_URL/api/preview" \
  -H 'content-type: application/json' \
  -d '{"url":"http://127.0.0.1:9/demo-article"}'

# Capture (synchronous with skip_enrich, or async_enrich: true for instant save + background enrichment)
curl -fsS -X POST "$DAEMON_URL/api/capture" \
  -H 'content-type: application/json' \
  -d '{"content":"...","intent":"...","async_enrich":true}'

# List, search (hybrid FTS5 + fuzzy), read, patch, re-enrich, delete
curl -fsS "$DAEMON_URL/api/captures?limit=50"
curl -fsS "$DAEMON_URL/api/search?q=pacing&pinned=true"
curl -fsS "$DAEMON_URL/api/captures/<id>"
curl -fsS -X PATCH "$DAEMON_URL/api/captures/<id>" -H 'content-type: application/json' -d '{"pinned":true}'
curl -fsS -X POST "$DAEMON_URL/api/captures/<id>/enrich"
curl -fsS -X DELETE "$DAEMON_URL/api/captures/<id>"

# Attachments and Spaces
curl -fsS "$DAEMON_URL/api/attachments/<filename>" -o "$EVIDENCE_DIR/attachment.png"
curl -fsS -X POST "$DAEMON_URL/api/spaces" -H 'content-type: application/json' -d '{"name":"Lab","description":"Notes"}'
curl -fsS -X DELETE "$DAEMON_URL/api/spaces/lab"
```

### 2. CLI (`$THATTHING_BIN --vault "$VAULT_DIR"`)

Always pass `--vault "$VAULT_DIR"` (never rely on default `~/ThatThing`):

```bash
"$THATTHING_BIN" --vault "$VAULT_DIR" status --json
"$THATTHING_BIN" --vault "$VAULT_DIR" capture "Fast pacing reference" --intent "editing inspo #video" --no-enrich --json
"$THATTHING_BIN" --vault "$VAULT_DIR" search "editng inspo" --json
"$THATTHING_BIN" --vault "$VAULT_DIR" get <id> --json
"$THATTHING_BIN" --vault "$VAULT_DIR" spaces --json
"$THATTHING_BIN" --vault "$VAULT_DIR" reindex
```

### 3. MCP Server (Streamable HTTP & stdio)

Streamable HTTP runs inside the daemon at `POST $DAEMON_URL/mcp` (returns `Mcp-Session-Id` header; enforces `Authorization: Bearer <token>` once `thing --vault "$VAULT_DIR" mcp-token` sets a token — query-string `?token=` is intentionally rejected):

```bash
curl -fsS -D "$EVIDENCE_DIR/mcp-init.headers" -X POST "$DAEMON_URL/mcp" \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}'
```

Stdio MCP runs directly against the isolated vault (one JSON-RPC object per line):

```bash
printf '%s\n%s\n' \
  '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}' \
  '{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"brain_search","arguments":{"query":"pacing"}}}' \
  | "$THATTHING_BIN" --vault "$VAULT_DIR" mcp
```

### 4. Side-Effect Inspection (Markdown + SQLite + Sync Ciphertext)

```bash
# Verify Markdown frontmatter & body written under captures/
ls -la "$VAULT_DIR/captures/"
cat "$VAULT_DIR/captures/<file>.md"

# Verify SQLite index row matches Markdown on disk (read-only query)
sqlite3 -header -column "$VAULT_DIR/.thatthing/index.sqlite" \
  "SELECT id, capture_type, space, title, pinned, status, enrichment_status FROM captures;"
```

### 5. Native macOS App (`ThatThingMac`)

Launch with `--with-macos` (auto-isolates on Desktop 3 via `THATTHING_DEV_SPACE`, routes logs to `$RUN_DIR/logs` via `THATTHING_LOG_DIR`, and skips Dock icon, menu bar item, and global shortcuts). Use dev hooks (`THATTHING_START_TAB=ask|brain|library`, `THATTHING_DEV_SETTINGS=general|capture|agents|sync|vault|updates|about`, `THATTHING_DEV_CAPTURE=1`, `THATTHING_DEV_ONBOARDING=0..5`) to open specific surfaces cleanly without touching the user's active desktop, and inspect `$RUN_DIR/logs/app.jsonl` + `$RUN_DIR/macos.log` for zero errors.

For live dogfooding diagnostics on the user's real installation, inspect `~/Library/Logs/ThatThing/daemon.log` and `~/Library/Logs/ThatThing/app.jsonl` (read-only).

## Evidence

All proof artifacts MUST be written to `$EVIDENCE_DIR` (`/tmp/thatthing-verify-evidence/<run-id>/`), which lives outside `/tmp/thatthing-verify-run-<run-id>/` and **survives `cleanup.sh`**.

**Proof standards:**
- **Real user paths only:** drive the live daemon HTTP endpoints, CLI commands, MCP JSON-RPC calls, sync CLI/HTTP endpoints, or `ThatThingMac` UI — never test-only endpoints or internal setters.
- **Action + resulting state:** save both the request/action (or command + exit code) and the resulting response/state — e.g., for async capture, record the initial `"enrichment_status":"pending"` response, the concurrent `PATCH` response, and the post-enrichment `"enrichment_status":"done"` response.
- **Verify side effects on disk:** pair HTTP/CLI/MCP responses with read-only checks of the `.md` file under `$VAULT_DIR/captures/`, the row in `$VAULT_DIR/.thatthing/index.sqlite`, attachment bytes under `$VAULT_DIR/attachments/`, or encrypted `ENG1` blobs on `thatthing-server`.
- **MCP transcripts:** save raw JSON-RPC request/response pairs (and response headers for Streamable HTTP `Mcp-Session-Id` / `401` auth checks) into `$EVIDENCE_DIR/<feature>/`.
- **macOS UI screenshots:** render deterministic 2x Retina offscreen PNG snapshots with `scripts/render-ui-snapshots.sh "$EVIDENCE_DIR/macos-ui/snapshots"` and inspect the PNGs directly (works even when Desktop 3 is offscreen, so never skip visual inspection of UI edits). When Desktop 3 is on-screen, also capture live window PNGs with `scripts/window-screenshot.sh` (`screencapture -l <wid> -o -x`) to confirm window identity and live daemon connection state.
- **Mocks only at external boundaries:** for deterministic URL enrichment without flaky public internet calls, serve an HTML fixture from a local ephemeral `127.0.0.1` HTTP server and record its PID in `extra_pids` (or stop it before cleanup). Never mock That Thing's own daemon, index, or vault I/O.
- **Verify harness registration safely:** Never run `thing connect all` against real `$HOME` configs; if verifying harness registration, override `HOME` to a disposable directory inside `$RUN_DIR` and inspect the target config files before and after.

## Cleanup

Always run [`scripts/cleanup.sh`](./scripts/cleanup.sh) when finished — including after failed runs, so broken attempts never strand processes or ports.

```bash
.agents/skills/verify-thatthing/scripts/cleanup.sh "$STATE_FILE"
```

Cleanup:
1. Sends `SIGTERM` (then `SIGKILL` after 3s if needed) **only** to the exact PIDs recorded in `state.json` (`macos_pid`, `daemon_pid`, `sync_server_pid`, and `extra_pids`).
2. Deletes `/tmp/thatthing-verify-run-<run-id>/` (temp vault, temp sync server data, logs, and `state.json`) after asserting it is neither `~/ThatThing` nor a parent of `$EVIDENCE_DIR`.
3. **Never deletes `/tmp/thatthing-verify-evidence/<run-id>/`** and prints the surviving file count.

Confirm post-cleanup:
```bash
ls -la "$EVIDENCE_DIR"
```

## Helpers

All scripts in `.agents/skills/verify-thatthing/scripts/` are executable (`chmod +x`):

| Helper | Invocation | Purpose |
| --- | --- | --- |
| [`scripts/launch.sh`](./scripts/launch.sh) | `.agents/skills/verify-thatthing/scripts/launch.sh [--with-sync] [--with-macos] [--rebuild] [--run-id <id>]` | Builds missing debug binaries, initializes temp vault, launches isolated daemon (and optional sync server / Mac app), waits for readiness, writes & prints `state.json`. |
| [`scripts/doctor.sh`](./scripts/doctor.sh) | `.agents/skills/verify-thatthing/scripts/doctor.sh <state.json>` | Read-only check: isolation guard, PID alive, port ownership, binary vs workspace version, `/api/health`, `/api/status`, writable vault & SQLite index. |
| [`scripts/cleanup.sh`](./scripts/cleanup.sh) | `.agents/skills/verify-thatthing/scripts/cleanup.sh <state.json>` | Kills only recorded PIDs, deletes temp run/vault dir, preserves `/tmp/thatthing-verify-evidence/<run-id>/`. |
| [`scripts/window-screenshot.sh`](./scripts/window-screenshot.sh) | `.agents/skills/verify-thatthing/scripts/window-screenshot.sh <pid> <out.png> [--main \| --floating]` | Resolves on-screen `CGWindowID` for `<pid>` via CoreGraphics and captures it with `screencapture -l <wid> -o -x`. |
| [`scripts/render-ui-snapshots.sh`](./scripts/render-ui-snapshots.sh) | `.agents/skills/verify-thatthing/scripts/render-ui-snapshots.sh <out-dir> [--rebuild]` | Renders 2x Retina offscreen PNG snapshots of `ThatThingMac` SwiftUI surfaces (Quick Capture states, Settings) with zero visible windows or Desktop Space dependency. |

## Feature Map & Maintenance

- Start from [`features/README.md`](./features/README.md) for the index of mapped user-facing features, baseline preconditions, and proof conventions.
- Run `/maintain-verification-skill` whenever routes, CLI flags, MCP tools, sync protocols, or macOS UI views change so the feature map stays accurate.

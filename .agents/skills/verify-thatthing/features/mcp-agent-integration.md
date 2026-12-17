# MCP agent integration

MCP agent integration exposes the user's Second Brain to any AI agent over both Streamable HTTP (`POST /mcp`, with optional bearer-token auth) and fast stdio (`thing mcp`), supporting all eight tools (`brain_search`, `brain_recent`, `brain_get`, `brain_list_spaces`, `brain_capture`, `brain_update`, `brain_delete`, `setup_status`).

## Sub-features

- `mcp-http-handshake` negotiates `initialize` over `POST /mcp`, returns `serverInfo.name == "thatthing"`, `instructions`, and an `Mcp-Session-Id` header, and lists all 8 tools via `tools/list`.
- `mcp-http-crud-and-dedup` executes `brain_capture` (including URL duplicate rejection unless `allow_duplicate: true`), `brain_update`, `brain_search` (with typo tolerance), `brain_recent` (pinned first), `brain_get`, `brain_list_spaces`, and `brain_delete` (soft archive default vs `permanent: true`).
- `mcp-http-bearer-auth` enforces HTTP `401` on `POST /mcp` once `thing --vault "$VAULT_DIR" mcp-token` sets a token (including rejecting query-string `?token=<token>`), and succeeds (`200`) only with `Authorization: Bearer <token>`.
- `mcp-named-remote-clients` runs `target/debug/thing-tunnel` against the isolated daemon with a stub `cloudflared` beside it, `THATTHING_VAULT` set to the temporary vault and a temporary `HOME`. The shared token keeps the `default` permissions, a token from `thing --vault "$VAULT_DIR" agents token create <name>` gets its own, and a revoked token gets `401` with `WWW-Authenticate: Bearer`.
- `mcp-keyed-and-batch-saves` sends the same `brain_capture_batch` twice (the second reports everything `unchanged`), then saves one key again and reads the old text with `brain_get` and `include_history: true`.
- `mcp-stdio-roundtrip` answers newline-delimited JSON-RPC over stdin/stdout via `thing --vault "$VAULT_DIR" mcp` and reads the same isolated vault.
- `mcp-setup-status` reports detected harnesses and brain counts via `setup_status` without modifying user harness configs.

## How to get to it (user POV)

- Connect an AI agent (Claude Desktop, Claude Code, Cursor, Codex, Windsurf, OpenCode, Antigravity) to `thing mcp` (stdio) or `http://127.0.0.1:<port>/mcp` (Streamable HTTP) via `thing connect all` or the **Connect Agents** screen in the macOS app.
- Ask the agent to search, list, read, save, update, or archive captures in That Thing.
- Run `thing mcp-token` (or `--rotate`) when securing `/mcp` behind a tunnel.

## Driving it with Streamable HTTP and stdio MCP

Preconditions:

- An isolated daemon is running and passes `.agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"`.
- `$DAEMON_URL`, `$VAULT_DIR`, `$EVIDENCE_DIR`, and `$THATTHING_BIN` are loaded from `$STATE_FILE`.
- Evidence subdirectory exists: `mkdir -p "$EVIDENCE_DIR/mcp"`.
- No `THATTHING_MCP_TOKEN` is exported in the current shell before starting the auth check.

- **Streamable HTTP initialize and tools/list.** Run:
  ```bash
  curl -fsS -D "$EVIDENCE_DIR/mcp/http-init.headers" -X POST "$DAEMON_URL/mcp" \
    -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}' \
    | tee "$EVIDENCE_DIR/mcp/http-init.json"
  curl -fsS -X POST "$DAEMON_URL/mcp" -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}' \
    | tee "$EVIDENCE_DIR/mcp/http-tools.json"
  ```
  `http-init.headers` includes `mcp-session-id`, `http-init.json` has `.result.serverInfo.name == "thatthing"`, and `http-tools.json` lists all 8 tools (`brain_search`, `brain_recent`, `brain_get`, `brain_list_spaces`, `brain_capture`, `brain_update`, `brain_delete`, `setup_status`).
- **Capture, duplicate guard, update, search, recent, and get over HTTP `/mcp`.** Run a `brain_capture` for a local non-routable URL (`http://127.0.0.1:9/pricing-tiers?utm_source=x`) so enrichment finishes immediately without network latency, then repeat with `http://127.0.0.1:9/pricing-tiers/`:
  ```bash
  curl -fsS -X POST "$DAEMON_URL/mcp" -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"brain_capture","arguments":{"content":"http://127.0.0.1:9/pricing-tiers?utm_source=x","intent":"three-tier pricing reference #design","title":"Three-Tier Pricing"}}}' \
    | tee "$EVIDENCE_DIR/mcp/http-capture.json"
  CAP_ID="$(jq -r '.result.content[0].text | fromjson | .id' "$EVIDENCE_DIR/mcp/http-capture.json")"

  curl -fsS -X POST "$DAEMON_URL/mcp" -H 'content-type: application/json' \
    -d '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"brain_capture","arguments":{"content":"http://127.0.0.1:9/pricing-tiers/","intent":"duplicate test"}}}' \
    | tee "$EVIDENCE_DIR/mcp/http-capture-dup.json"
  ```
  First call returns `"saved": true` and writes a Markdown file in `$VAULT_DIR/captures/`; second returns `"saved": false`, `"duplicate": true`, and `"existing.id": "$CAP_ID"`.
- **Update, pin, search with typo, recent, and full get.** Run `brain_update` (`pinned: true`, updated `body`), `brain_search` (`query: "prcing tiers"`, `pinned_only: true`), `brain_recent` (`limit: 5`), `brain_get` (`id: "$CAP_ID"`), and `brain_list_spaces`, saving transcripts under `$EVIDENCE_DIR/mcp/`. Verify `brain_search` returns `$CAP_ID`, `brain_recent` places the pinned capture first, and `brain_get` returns the updated Markdown body.
- **Stdio MCP roundtrip against the same vault.** Run:
  ```bash
  printf '%s\n%s\n%s\n' \
    '{"jsonrpc":"2.0","id":10,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}' \
    '{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"brain_search","arguments":{"query":"pricing"}}}' \
    '{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"setup_status","arguments":{"detail":"summary"}}}' \
    | "$THATTHING_BIN" --vault "$VAULT_DIR" mcp \
    | tee "$EVIDENCE_DIR/mcp/stdio-transcript.jsonl"
  ```
  Exit code `0`; 3 JSON-RPC responses printed (1 per line); line 2 contains `$CAP_ID`; line 3 reports `"brain.captures" >= 1`.
- **Soft delete vs permanent delete.** Call `brain_delete` with `{"id":"$CAP_ID"}` (soft archive -> `"archived": true`, hidden from `brain_search`, `.md` file still on disk), then `brain_delete` with `{"id":"$CAP_ID","permanent":true}` (`"permanent": true`, `.md` file removed, `brain_get` returns `isError: true`).
- **Bearer token auth enforcement on `/mcp`.** Generate a token in the isolated vault and verify unauthenticated `401` vs authenticated `200`:
  ```bash
  MCP_TOKEN="$("$THATTHING_BIN" --vault "$VAULT_DIR" mcp-token)"
  curl -sS -o /dev/null -w '%{http_code}\n' -X POST "$DAEMON_URL/mcp" \
    -H 'content-type: application/json' -d '{"jsonrpc":"2.0","id":20,"method":"ping","params":{}}' \
    | tee "$EVIDENCE_DIR/mcp/http-auth-missing.status"
  curl -fsS -X POST "$DAEMON_URL/mcp" \
    -H 'content-type: application/json' \
    -H "Authorization: Bearer ${MCP_TOKEN}" \
    -d '{"jsonrpc":"2.0","id":21,"method":"ping","params":{}}' \
    | tee "$EVIDENCE_DIR/mcp/http-auth-valid.json"
  ```
  Unauthenticated request returns `401`; Bearer-authenticated request returns `200` with `{"jsonrpc":"2.0","id":21,"result":{}}`.

## Gotchas

- Never run `thing connect all` or `POST /api/harnesses/register-mcp` with your real `HOME` during verification — it rewrites real Claude/Cursor/Codex/OpenCode/Antigravity config files in `~` to point at the temporary vault path! If you need to prove harness registration, run the CLI with `HOME="$RUN_DIR/fake-home"` containing stub config dirs.
- `GET /mcp` requires `Accept: text/event-stream` (returns `405 Method Not Allowed` without it) and stays open as an SSE stream; use `--max-time 2` if probing SSE headers.
- JSON-RPC notifications (messages without an `"id"` field, like `notifications/initialized`) return HTTP `202 Accepted` on `/mcp` and emit no stdout line on stdio `thing mcp`.
- `brain_capture` over live daemon/stdio attempts URL enrichment when given an `http(s)` URL; use a fast `127.0.0.1` URL or plain text note unless specifically testing live enrichment.

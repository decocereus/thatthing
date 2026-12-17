# Quick capture and enrichment

Quick capture lets a user drop a URL, note, or screenshot with a one-line intent so it saves immediately as plain Markdown, enriches link metadata and readable content in the background without clobbering concurrent user edits, detects duplicate URLs before saving, and keeps the SQLite index synchronized with disk files.

## Sub-features

- `capture-preview` returns detected `capture_type`, `suggested_space`, and `already_saved_id` (`null` before save, capture ID after save across normalized URLs).
- `capture-async-save` saves an `async_enrich: true` URL capture in under 300ms with `enrichment_status: "pending"` before the remote page responds.
- `capture-concurrent-patch` accepts `PATCH /api/captures/{id}` edits (title, intent, pinned, tags) while enrichment is still `"pending"`, and preserves those edits once enrichment finishes with `enrichment_status: "done"` and merged article body.
- `capture-screenshot` decodes inline `attachment_base64`, writes `attachments/<file>.png`, serves it at `GET /api/attachments/{filename}` with `image/png` and PNG magic bytes, and deletes the attachment when the capture is deleted.
- `capture-re-enrich` re-fetches and updates a capture on demand via `POST /api/captures/{id}/enrich`.
- `capture-cli-and-watcher` saves a capture via `thing capture` and picks up external edits to Markdown files in `$VAULT_DIR/captures/` live in SQLite.

## How to get to it (user POV)

- Press `⌥⌘E` from any macOS app (or click `Capture` in the That Thing dashboard / `File -> Quick Capture`) to open the floating Quick Capture HUD.
- Send `POST /api/preview`, `POST /api/capture`, `PATCH /api/captures/{id}`, `POST /api/captures/{id}/enrich`, or `DELETE /api/captures/{id}` to the local daemon.
- Run `thing --vault <dir> capture <content> --intent <intent>` in a terminal.
- Call `brain_capture` over MCP.
- Edit a `.md` file directly inside `<vault>/captures/` with Obsidian or any text editor while the daemon runs.

## Driving it with That Thing daemon HTTP API and CLI

Preconditions:

- An isolated daemon is launched via `.agents/skills/verify-thatthing/scripts/launch.sh` and passes `.agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"`.
- `$DAEMON_URL`, `$VAULT_DIR`, `$EVIDENCE_DIR`, and `$THATTHING_BIN` are loaded from `$STATE_FILE`.
- Evidence subdirectory exists: `mkdir -p "$EVIDENCE_DIR/quick-capture"`.
- A deterministic local slow HTML fixture server is started on an ephemeral port (serves a ~700ms delayed HTML article titled `Why Pacing Beats Polish` by `Mock Author`, so background enrichment can be observed mid-flight without external network flakiness):
  ```bash
  python3 - "$EVIDENCE_DIR/quick-capture/fixture.port" <<'PY' >"$EVIDENCE_DIR/quick-capture/fixture.log" 2>&1 &
  import http.server, socketserver, sys, time
  HTML = """<!doctype html><html><head><title>Why Pacing Beats Polish</title>
  <meta property="og:title" content="Why Pacing Beats Polish">
  <meta name="author" content="Mock Author"></head>
  <body><article><h1>Why Pacing Beats Polish</h1>""" + "".join(
      f"<p>Point {i}. Editors who cut for rhythm keep viewers watching longer than editors who polish every frame, because pacing sets expectations and rewards attention.</p>"
      for i in range(8)
  ) + "</article></body></html>"
  class H(http.server.BaseHTTPRequestHandler):
      def do_GET(self):
          time.sleep(0.7)
          body = HTML.encode()
          self.send_response(200)
          self.send_header("Content-Type", "text/html; charset=utf-8")
          self.send_header("Content-Length", str(len(body)))
          self.end_headers()
          self.wfile.write(body)
      def log_message(self, *a): pass
  srv = socketserver.TCPServer(("127.0.0.1", 0), H)
  open(sys.argv[1], "w").write(str(srv.server_address[1]))
  srv.serve_forever()
  PY
  FIXTURE_PID=$!
  for _ in $(seq 1 30); do [ -s "$EVIDENCE_DIR/quick-capture/fixture.port" ] && break; sleep 0.05; done
  FIXTURE_URL="http://127.0.0.1:$(cat "$EVIDENCE_DIR/quick-capture/fixture.port")"
  ```
  Record `FIXTURE_PID` in `extra_pids` (or kill it explicitly when the fixture phase ends).

- **Preview before save.** Request a link preview for the fixture URL. Run `curl -fsS -X POST "$DAEMON_URL/api/preview" -H 'content-type: application/json' -d "{\"url\":\"${FIXTURE_URL}/pacing-guide\"}" | tee "$EVIDENCE_DIR/quick-capture/preview-before.json"`. JSON contains `"capture_type"`, `"suggested_space"`, and `"already_saved_id": null`.
- **Async capture (untouched + edited).** Submit two captures with `"async_enrich": true` and measure elapsed time. Run:
  ```bash
  curl -fsS -w '\ntime_total=%{time_total}\n' -X POST "$DAEMON_URL/api/capture" \
    -H 'content-type: application/json' \
    -d "{\"content\":\"${FIXTURE_URL}/untouched\",\"intent\":\"look at this pacing article later\",\"async_enrich\":true}" \
    | tee "$EVIDENCE_DIR/quick-capture/async-untouched-initial.txt"
  curl -fsS -w '\ntime_total=%{time_total}\n' -X POST "$DAEMON_URL/api/capture" \
    -H 'content-type: application/json' \
    -d "{\"content\":\"${FIXTURE_URL}/edited?utm_source=feed\",\"intent\":\"look at this later\",\"async_enrich\":true}" \
    | tee "$EVIDENCE_DIR/quick-capture/async-edited-initial.txt"
  ```
  Both return in `< 0.3s` (before the 700ms fixture responds) with `.frontmatter.enrichment_status == "pending"`. Extract `UNTOUCHED_ID` and `EDITED_ID` from line 1 of each response.
- **Concurrent mid-flight PATCH.** Immediately edit `EDITED_ID` while enrichment is still `"pending"`. Run:
  ```bash
  curl -fsS -X PATCH "$DAEMON_URL/api/captures/${EDITED_ID}" \
    -H 'content-type: application/json' \
    -d '{"title":"My pacing reference","intent":"cite in the pacing essay","pinned":true,"tags":["essay","#Rhythm"]}' \
    | tee "$EVIDENCE_DIR/quick-capture/midflight-patch.json"
  ```
  Response shows `"enrichment_status": "pending"`, `"title": "My pacing reference"`, `"pinned": true`, and normalized tags `["essay","rhythm"]`.
- **Observe background enrichment completion.** Poll `GET /api/captures/{id}` (every 100ms up to 5s) until both captures leave `"pending"`, saving final JSONs to `$EVIDENCE_DIR/quick-capture/untouched-done.json` and `$EVIDENCE_DIR/quick-capture/edited-done.json`. For `UNTOUCHED_ID`: `enrichment_status == "done"`, `title == "Why Pacing Beats Polish"`, `author == "Mock Author"`, `type == "article"`, and `body` contains `Editors who cut for rhythm`. For `EDITED_ID`: `enrichment_status == "done"`, user edits (`title == "My pacing reference"`, `intent == "cite in the pacing essay"`, `pinned == true`, `tags == ["essay","rhythm"]`) survived intact, AND `body` contains `Editors who cut for rhythm`.
- **Duplicate detection via preview.** Preview the normalized URL (trailing slash, no `utm_source`). Run `curl -fsS -X POST "$DAEMON_URL/api/preview" -H 'content-type: application/json' -d "{\"url\":\"${FIXTURE_URL}/edited/\"}" | tee "$EVIDENCE_DIR/quick-capture/preview-duplicate.json"`. Response has `"already_saved_id": "<EDITED_ID>"`.
- **Screenshot attachment capture, fetch, and delete.** Post a 1x1 PNG via `attachment_base64` (`iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=`, `attachment_ext: "png"`, `capture_type: "screenshot"`). Save JSON to `$EVIDENCE_DIR/quick-capture/screenshot-save.json`. Fetch `GET "$DAEMON_URL/api/attachments/<filename>"` with `-D "$EVIDENCE_DIR/quick-capture/attachment.headers"` and verify HTTP `200`, `content-type: image/png`, and valid PNG magic bytes (`89 50 4e 47`). Delete the screenshot capture (`DELETE "$DAEMON_URL/api/captures/<shot_id>"`) and confirm `GET /api/attachments/<filename>` now returns HTTP `404`.
- **CLI capture and side-effect proof.** Run `"$THATTHING_BIN" --vault "$VAULT_DIR" capture "Cut on motion for invisible edits" --intent "editing principle #video" --no-enrich --json | tee "$EVIDENCE_DIR/quick-capture/cli-capture.json"` (exit `0`). Then inspect both disk Markdown and SQLite:
  ```bash
  ls -la "$VAULT_DIR/captures" > "$EVIDENCE_DIR/quick-capture/vault-captures-ls.txt"
  head -n 30 "$VAULT_DIR/$(jq -r '.rel_path' "$EVIDENCE_DIR/quick-capture/edited-done.json")" \
    > "$EVIDENCE_DIR/quick-capture/edited-markdown.txt"
  sqlite3 -header -column "$VAULT_DIR/.thatthing/index.sqlite" \
    "SELECT id, capture_type, space, title, pinned, status, enrichment_status FROM captures ORDER BY captured_at;" \
    | tee "$EVIDENCE_DIR/quick-capture/sqlite-captures.txt"
  ```
  Markdown frontmatter and SQLite rows agree with the HTTP responses for `UNTOUCHED_ID`, `EDITED_ID`, and the CLI capture. Stop `$FIXTURE_PID` when finished (`kill -TERM "$FIXTURE_PID"`).

## Gotchas

- Synchronous captures (`async_enrich: false`, the default) omit `enrichment_status` from frontmatter JSON; only `async_enrich: true` URL captures set `"pending"` -> `"done"` / `"failed"`.
- `POST /api/preview` serializes `"capture_type"`, not `"type"`, whereas `CaptureFrontmatter` and `SearchHit` serialize `"type"`.
- `PATCH /api/captures/{id}` rejects an empty title with HTTP `400` (`title cannot be empty`) and normalizes tags by stripping `#`, lowercasing, sorting, and deduplicating.
- The live filesystem watcher (`thatthing-capture-watcher`) debounces external `.md` edits by 400ms; wait at least 600ms before querying SQLite/HTTP after editing a `.md` file directly.
- Always stop the local fixture HTTP server (`kill -TERM "$FIXTURE_PID"`) so no background Python process is left behind.

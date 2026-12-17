# Hybrid search and recall

Hybrid search and recall lets a user find saved captures by intent, title, author, domain, or body text — even with typos — filter by Space, type, pin, or archive status, manage custom Spaces, and cleanly handle empty queries or zero-match states across HTTP and CLI.

## Sub-features

- `search-typo-fuzzy` finds captures despite misspelled queries (e.g., `typogrphy` matching `typography` / `Variable Fonts`).
- `search-filters` narrows results by `space`, `type`, and `pinned=true` on both `GET /api/search` and `GET /api/captures`.
- `search-archive-visibility` hides soft-archived captures by default and surfaces them only when `include_archived=true`.
- `search-empty-state` returns an empty JSON array `[]` (HTTP `200`) and CLI `[]` for an unmatched query without error.
- `spaces-crud-reassign` creates a custom Space, lists its capture count, rejects duplicate slugs with HTTP `409`, and moves its captures back to `inbox` when the Space is deleted.
- `search-cli` returns matching captures with `--json` from `thing --vault <dir> search`.

## How to get to it (user POV)

- Press `⌥⌘K` from any macOS app to open the floating Instant Recall HUD and type a query.
- Press `⌘F` (or click the search field `Search by intent, title, or content`) in the middle column of the That Thing dashboard, and filter via sidebar sections (`All Captures`, `Pinned`, `Inbox`, `Archived`, `Types`, `Spaces`).
- Send `GET /api/search`, `GET /api/captures`, `GET/POST /api/spaces`, or `DELETE /api/spaces/{slug}` to the local daemon.
- Run `thing --vault <dir> search <query> [--space ...] [--type ...] [--pinned] --json` or `thing --vault <dir> spaces --json` in a terminal.

## Driving it with That Thing daemon HTTP API and CLI

Preconditions:

- An isolated daemon is running and passes `.agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"`.
- `$DAEMON_URL`, `$VAULT_DIR`, `$EVIDENCE_DIR`, and `$THATTHING_BIN` are loaded from `$STATE_FILE`.
- Evidence subdirectory exists: `mkdir -p "$EVIDENCE_DIR/hybrid-search"`.

- **Create a custom Space and check duplicate guard.** Run:
  ```bash
  curl -fsS -X POST "$DAEMON_URL/api/spaces" -H 'content-type: application/json' \
    -d '{"name":"Typography Lab","description":"Type systems, optical sizing, and kerning"}' \
    | tee "$EVIDENCE_DIR/hybrid-search/spaces-created.json"
  curl -sS -o "$EVIDENCE_DIR/hybrid-search/spaces-dup.json" -w '%{http_code}\n' \
    -X POST "$DAEMON_URL/api/spaces" -H 'content-type: application/json' \
    -d '{"name":"typography lab"}'
  ```
  First request returns `200` containing slug `"typography-lab"`; second returns HTTP `409`.
- **Seed two distinct captures.** Save a pinned article in `typography-lab` and an unpinned note in `building` (both `skip_enrich: true`):
  ```bash
  CAP_A="$(curl -fsS -X POST "$DAEMON_URL/api/capture" -H 'content-type: application/json' \
    -d '{"content":"Optical sizing axes and kerning pairs for editorial headlines.","intent":"reference for editorial typography","title":"Variable Fonts & Optical Sizing","space":"typography-lab","capture_type":"article","tags":["typography","fonts"],"skip_enrich":true}')"
  ID_A="$(printf '%s' "$CAP_A" | jq -r '.frontmatter.id')"
  curl -fsS -X PATCH "$DAEMON_URL/api/captures/${ID_A}" -H 'content-type: application/json' -d '{"pinned":true}' >/dev/null

  CAP_B="$(curl -fsS -X POST "$DAEMON_URL/api/capture" -H 'content-type: application/json' \
    -d '{"content":"Async work queue design with bounded semaphores.","intent":"backend concurrency pattern","title":"Bounded Semaphore Queue","space":"building","capture_type":"note","tags":["rust"],"skip_enrich":true}')"
  ID_B="$(printf '%s' "$CAP_B" | jq -r '.frontmatter.id')"
  ```
- **Typo-tolerant fuzzy search + pinned filter.** Query `typogrphy` with `pinned=true`. Run `curl -fsS "$DAEMON_URL/api/search?q=typogrphy&pinned=true" | tee "$EVIDENCE_DIR/hybrid-search/search-typo-pinned.json"`. Result array has length `1`, `.[0].id == "$ID_A"`, `.[0].pinned == true`, and `.[0].score > 0`.
- **Type and Space filter.** Run `curl -fsS "$DAEMON_URL/api/captures?space=building&type=note" | tee "$EVIDENCE_DIR/hybrid-search/filter-building-note.json"`. Result array contains only `$ID_B`.
- **Soft-archive hides from search, `include_archived=true` reveals it.** Run:
  ```bash
  curl -fsS -X PATCH "$DAEMON_URL/api/captures/${ID_A}" -H 'content-type: application/json' -d '{"status":"archived"}' >/dev/null
  curl -fsS "$DAEMON_URL/api/search?q=typography" | tee "$EVIDENCE_DIR/hybrid-search/search-after-archive.json"
  curl -fsS "$DAEMON_URL/api/captures?include_archived=true" | tee "$EVIDENCE_DIR/hybrid-search/list-include-archived.json"
  curl -fsS -X PATCH "$DAEMON_URL/api/captures/${ID_A}" -H 'content-type: application/json' -d '{"status":"active"}' >/dev/null
  ```
  `search-after-archive.json` is `[]`; `list-include-archived.json` has length `2` including `$ID_A` with `"status":"archived"`.
- **Empty-match state (HTTP + CLI).** Run:
  ```bash
  curl -fsS "$DAEMON_URL/api/search?q=xylophonequasar" | tee "$EVIDENCE_DIR/hybrid-search/search-empty-http.json"
  "$THATTHING_BIN" --vault "$VAULT_DIR" search "xylophonequasar" --json | tee "$EVIDENCE_DIR/hybrid-search/search-empty-cli.json"
  ```
  Both output `[]` with exit code `0`.
- **CLI typo search.** Run `"$THATTHING_BIN" --vault "$VAULT_DIR" search "typogrphy" --pinned --json | tee "$EVIDENCE_DIR/hybrid-search/search-typo-cli.json"`. Exit `0`; stdout is a JSON array whose first element has `id == "$ID_A"`.
- **Delete Space reassigns captures to `inbox`.** Run `curl -fsS -X DELETE "$DAEMON_URL/api/spaces/typography-lab" | tee "$EVIDENCE_DIR/hybrid-search/spaces-after-delete.json"`, then confirm via both HTTP and SQLite:
  ```bash
  curl -fsS "$DAEMON_URL/api/captures/${ID_A}" | jq '.frontmatter.space' | tee "$EVIDENCE_DIR/hybrid-search/reassigned-space.txt"
  sqlite3 -header -column "$VAULT_DIR/.thatthing/index.sqlite" "SELECT id, space, pinned, status FROM captures ORDER BY id;" \
    | tee "$EVIDENCE_DIR/hybrid-search/sqlite-after-space-delete.txt"
  ```
  `"typography-lab"` is absent from `spaces-after-delete.json` and `$ID_A` now has `space == "inbox"` in both Markdown/HTTP and SQLite.

## Gotchas

- `DELETE /api/spaces/inbox` is forbidden by design and returns HTTP `400` (`the inbox space cannot be deleted`).
- `GET /api/captures` sorts newest-first unless `sort=pinned` is passed; `GET /api/search` ranks by hybrid relevance score with a pin boost.
- `GET /api/captures?space=all` and `type=all` are treated as unfiltered by the daemon; pass an actual space slug (`inbox`, `building`, `video-editing`, `agency`, `reading`, `personal`, or a custom slug).
- Deleting a capture (`DELETE /api/captures/{id}`) permanently removes the `.md` file and attachment; soft-archiving is done via `PATCH /api/captures/{id}` with `{"status":"archived"}`.

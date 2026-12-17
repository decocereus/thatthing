# E2EE sync

End-to-end encrypted sync lets a user connect two or more vaults (devices) to `thatthing-server`, encrypt every Markdown capture and attachment locally with Argon2id + XChaCha20-Poly1305 (`ENG1` ciphertext format) before upload so the server never sees plaintext, pull decrypted captures onto another device with immediate SQLite reindexing, and preserve conflict copies when both devices edit the same file offline.

## Sub-features

- `sync-register-devices` registers Device A (`thing login --server <url>`) to create a vault ID + salt and joins Device B (`thing login --server <url> --vault-id <id>`) with the exact same `key_salt_b64`.
- `sync-push-encrypted` pushes a capture from Device A and verifies every blob stored under the server's `blobs/` directory starts with the `ENG1` magic header and contains zero plaintext from the capture.
- `sync-pull-and-index` pulls encrypted changes onto Device B (`thing sync --passphrase ...`), decrypts the `.md` file into Device B's vault, and makes it immediately searchable via `thing search`.
- `sync-daemon-api` triggers a sync cycle through the live daemon's `POST /api/sync` endpoint and verifies `GET /api/status` reports `sync.enabled == true`, `last_synced_rev >= 1`, and `pending_changes == 0`.
- `sync-conflict-copy` creates concurrent offline edits to `rules/AGENTS.md` on Device A and Device B and verifies Device B preserves a `.conflict-<short_dev>.md` file instead of silently overwriting data.

## How to get to it (user POV)

- Run `thing login --server <url>` on Device A and `thing login --server <url> --vault-id <vault_id>` on Device B.
- Run `thing sync --passphrase <passphrase>` on each device, or enter the passphrase and click sync in **Sync & Vault** in the macOS app (which calls `POST /api/sync`).
- Run `thing daemon --passphrase <passphrase>` for periodic 15-second background sync.

## Driving it with launch.sh --with-sync and two isolated vaults

Preconditions:

- Launch an isolated daemon (Device A) + isolated `thatthing-server` using `.agents/skills/verify-thatthing/scripts/launch.sh --with-sync` and confirm `.agents/skills/verify-thatthing/scripts/doctor.sh "$STATE_FILE"` passes.
- Load `$DAEMON_URL`, `$VAULT_DIR` (Device A), `$SYNC_URL`, `$EVIDENCE_DIR`, `$THATTHING_BIN`, and `RUN_DIR` / `SYNC_SERVER_DIR` from `$STATE_FILE`:
  ```bash
  RUN_DIR="$(jq -r '.run_dir' "$STATE_FILE")"
  SYNC_SERVER_DIR="$(jq -r '.sync_server_dir' "$STATE_FILE")"
  VAULT_B="${RUN_DIR}/vault-device-b"
  mkdir -p "$VAULT_B" "$EVIDENCE_DIR/e2ee-sync"
  "$THATTHING_BIN" --vault "$VAULT_B" init >"$EVIDENCE_DIR/e2ee-sync/init-b.txt"
  ```
- Choose a test passphrase: `TEST_PASS="verify-sync-passphrase-2026"`.

- **Register Device A and join Device B to the same vault.** Run:
  ```bash
  "$THATTHING_BIN" --vault "$VAULT_DIR" login --server "$SYNC_URL" | tee "$EVIDENCE_DIR/e2ee-sync/login-a.txt"
  VAULT_ID="$(awk '/vault_id:/ {print $2}' "$EVIDENCE_DIR/e2ee-sync/login-a.txt")"
  "$THATTHING_BIN" --vault "$VAULT_B" login --server "$SYNC_URL" --vault-id "$VAULT_ID" | tee "$EVIDENCE_DIR/e2ee-sync/login-b.txt"
  ```
  Both commands exit `0` and report the same `vault_id`. Confirm `key_salt_b64` in `$VAULT_DIR/thatthing.toml` matches `$VAULT_B/thatthing.toml`.
- **Capture a unique sentinel on Device A and push via daemon `POST /api/sync`.** Run:
  ```bash
  curl -fsS -X POST "$DAEMON_URL/api/capture" -H 'content-type: application/json' \
    -d '{"content":"SENTINEL-PLAINTEXT-SECRET-9942: cut on motion for kinetic video transitions.","intent":"sync test pacing inspo","title":"Synced Kinetic Transitions","skip_enrich":true}' \
    | tee "$EVIDENCE_DIR/e2ee-sync/capture-a.json"
  curl -fsS -X POST "$DAEMON_URL/api/sync" -H 'content-type: application/json' \
    -d "{\"passphrase\":\"${TEST_PASS}\"}" \
    | tee "$EVIDENCE_DIR/e2ee-sync/sync-push-a.json"
  ```
  `sync-push-a.json` reports `.pushed >= 1` and `.latest_rev >= 1`.
- **Prove ciphertext-only storage on `thatthing-server`.** Inspect every blob under `$SYNC_SERVER_DIR/blobs`:
  ```bash
  python3 - "$SYNC_SERVER_DIR/blobs" > "$EVIDENCE_DIR/e2ee-sync/server-blob-audit.txt" <<'PY'
  import os, sys
  root = sys.argv[1]
  files = []
  for dirpath, _, names in os.walk(root):
      for n in names:
          p = os.path.join(dirpath, n)
          raw = open(p, "rb").read()
          assert raw[:4] == b"ENG1", f"Missing ENG1 header in {p}: {raw[:8]!r}"
          assert b"SENTINEL-PLAINTEXT-SECRET-9942" not in raw, f"Plaintext leaked in {p}!"
          assert b"Synced Kinetic Transitions" not in raw, f"Title leaked in {p}!"
          files.append((p, len(raw)))
  assert files, "No encrypted blobs found on server"
  print(f"Verified {len(files)} server blob(s): all start with ENG1 and contain zero plaintext.")
  for p, sz in files:
      print(f"  {os.path.relpath(p, root)} ({sz} bytes)")
  PY
  cat "$EVIDENCE_DIR/e2ee-sync/server-blob-audit.txt"
  ```
  Exit `0`: every blob begins with `ENG1` and zero plaintext appears anywhere in server blobs.
- **Pull onto Device B and verify decrypted Markdown + searchability.** Run:
  ```bash
  "$THATTHING_BIN" --vault "$VAULT_B" sync --passphrase "$TEST_PASS" | tee "$EVIDENCE_DIR/e2ee-sync/sync-pull-b.txt"
  "$THATTHING_BIN" --vault "$VAULT_B" search "kinetic transitions" --json | tee "$EVIDENCE_DIR/e2ee-sync/search-b.json"
  ```
  `sync-pull-b.txt` reports `pulled >= 1`, `search-b.json` contains `Synced Kinetic Transitions`, and the decrypted `.md` file exists under `$VAULT_B/captures/`.
- **Prove offline conflict-copy preservation.** Edit `rules/AGENTS.md` on Device A and push, then edit `rules/AGENTS.md` differently on Device B and sync:
  ```bash
  printf '# Rules edited on Device A\n' > "$VAULT_DIR/rules/AGENTS.md"
  "$THATTHING_BIN" --vault "$VAULT_DIR" sync --passphrase "$TEST_PASS" | tee "$EVIDENCE_DIR/e2ee-sync/conflict-push-a.txt"
  printf '# Rules edited offline on Device B\n' > "$VAULT_B/rules/AGENTS.md"
  "$THATTHING_BIN" --vault "$VAULT_B" sync --passphrase "$TEST_PASS" | tee "$EVIDENCE_DIR/e2ee-sync/conflict-pull-b.txt"
  ls -la "$VAULT_B/rules/" | tee "$EVIDENCE_DIR/e2ee-sync/conflict-files-b.txt"
  ```
  `conflict-pull-b.txt` reports `conflicts 1` and `$VAULT_B/rules/` contains both `AGENTS.md` and `AGENTS.conflict-<short_dev>.md`.

## Gotchas

- `thatthing.toml` is intentionally NOT synced (it stores device-specific `device_id`, `auth_token`, and local paths). Sync pushes vault content files (`captures/`, `attachments/`, `rules/AGENTS.md`, `mcps.toml`, `skills/`).
- Once a daemon receives a passphrase via `POST /api/sync`, it caches the derived `VaultKey` in memory and runs background sync every 15 seconds. For deterministic conflict testing, either run `thing sync` via CLI or finish the conflict step promptly before the 15s tick.
- `thatthing-server` uses local SQLite + local blobs only when `DATABASE_URL` and `R2_*` env vars are unset. Make sure none of those production env vars are exported in your shell before running `launch.sh --with-sync`.
- Wrong passphrases fail decryption when pulling on Device B; both devices MUST use the exact same passphrase and `key_salt_b64` (returned by the server on `login --vault-id`).

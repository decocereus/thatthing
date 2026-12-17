---
name: verify-thatthing-sync-formal
description: "Model-check That Thing's E2EE multi-device sync protocol (SyncEngine::sync_once in crates/sync, commit_entry/pull_changes in crates/server) with TLA+/TLC across every interleaving of two devices, crashes, retries and concurrent edits. Use before and after any change to crates/sync/src/lib.rs, crates/server/src/lib.rs, crates/server/src/store.rs, or the sync types in crates/protocol/src/lib.rs, and whenever someone asks whether sync can lose, overwrite, or skip a user's notes or captures."
---

# Verify That Thing sync with TLA+

That Thing's promise: a capture saved on one device shows up on the others, and no device's version is ever silently lost or overwritten. Tests run one schedule of events. This check runs all of them, within small bounds: two devices (`mac`, `phone`), one or two vault files, a few saves, one user delete, and one crash or network error at any point in `sync_once`.

`tla/ThatThingSync.tla` is a model of the real code. Each action is one await-delimited block of `sync_once` or one server call. `run-tlc.sh` runs TLC on every `tla/*.cfg` and compares each result with the expected result in the config's first line.

## When to use

Run it when a diff touches any covered function below. That includes changes to `base_rev` handling, `last_synced_rev`, `local_dirty`, conflict-copy naming, the order of pull/push/delete, when `save_state` runs, or the SQL in `commit_entry` / `pull_changes`. Run it before the change, to see the baseline, and after.

## Run it

```bash
.agents/skills/verify-thatthing-sync-formal/run-tlc.sh            # all configs, ~45 s
.agents/skills/verify-thatthing-sync-formal/run-tlc.sh sqlite_occ  # one config
```

It exits 0 when every config gives its expected result. Full TLC output and counterexample traces go to `$TLC_OUT` (default: a new temp dir, printed at the end). Delete that dir when you are done. Tool versions are pinned and SHA-256 checked: `tla2tools.jar` v1.7.4 (TLC 2.19). Java comes from `$THATTHING_TLC_JAVA`, then a working `java` on PATH, then a pinned Temurin 21.0.9+10 JRE that the script downloads into `~/.cache/thatthing-formal` (macOS arm64 only). On this Mac `/usr/bin/java` is only a stub, so the script uses the cached JRE.

Read every TLC result with the `/statechart` skill. For a violation, it shows the shortest counterexample path in plain words. For a pass, it draws how the system moves between states. Retell any counterexample in the code's terms (which device, which `sync_once` step, which file:line) before you act on it.

## Properties

| Property (in `ThatThingSync.tla`) | Plain meaning | Harm if broken |
|---|---|---|
| `NoBlindOverwrite` | The server replaces a stored version only when the pushing device holds it: the pushed content builds on it, the device has it as a conflict copy, or its user deleted it. A stale push comes back as `Conflict`. | Another device's edit disappears from the server without anyone seeing it. |
| `RevsUnique`, `RevsMonotonic` | `vaults.latest_rev` never goes down. Every row write gets a fresh rev, larger than the row's old rev and equal to the new `latest_rev`. | Pulls by `rev > since_rev` miss or repeat changes. |
| `NoSkippedRevision` | When a device has saved `last_synced_rev = c`, it has applied every server row with `rev <= c`. | That row is never pulled again, so the device never sees that capture or edit. |
| `NoSilentLoss` | Every version any user saved still exists somewhere a user can find it (a vault file, a `*.conflict-<dev>.*` copy, or the server row), or a later version built on it does, or a user deleted it on purpose. | A note or capture is gone from every device and the server, and nothing tells the user. |

## Expected results (all 5 findings F1–F5 fixed)

| Config | Backend, bounds | Expected |
|---|---|---|
| `sqlite_occ` | SQLite; 1 path, 3 saves, 1 delete, 1 crash, rev ≤ 5; no saves while a sync is in flight | PASS: `TypeOK RevsUnique NoBlindOverwrite NoSilentLoss NoSkippedRevision` + `RevsMonotonic` |
| `sqlite_2paths` | SQLite; 2 paths, 2 saves, 1 delete, 1 crash, rev ≤ 4; no saves while a sync is in flight | PASS: `TypeOK RevsUnique NoBlindOverwrite NoSilentLoss NoSkippedRevision` + `RevsMonotonic` |
| `f1_cursor_skip` | SQLite; 2 paths, 2 saves | PASS (`NoSkippedRevision`, regression guard for F1) |
| `f2_conflict_copy_overwrite` | SQLite; 1 path, 3 saves, 1 delete, 1 crash | PASS (`NoSilentLoss`, regression guard for F2) |
| `f3_save_during_download` | SQLite; saves allowed during sync | PASS (`NoSilentLoss`, regression guard for F3) |
| `f4_postgres_new_row_race` | Postgres; 1 path, 2 saves | PASS (`NoSilentLoss`, regression guard for F4) |
| `f5_push_hash_race` | SQLite; saves allowed during sync | PASS (`NoBlindOverwrite`, regression guard for F5) |

### Resolved Findings (F1–F5 regression guards)

- **F1 (`NoSkippedRevision` — fixed):** `sync_once` no longer advances `state.last_synced_rev` on push `Committed`, push `Conflict`, or delete `Committed`; only the pull phase advances `last_synced_rev`. Pull also skips entries already tracked at `t.rev >= entry.rev` so re-seeing own pushes never creates spurious self-conflicts.
- **F2 (`NoSilentLoss` — fixed):** `write_conflict_copy` (`crates/sync/src/lib.rs:660`) names conflict copies with `device_id`, `rev`, and `plaintext_hash` prefix (`<stem>.conflict-<dev>-r<rev>-<hash8>.<ext>`) and creates them atomically via `hard_link` (with `create_new` fallback on filesystems without hard links) and collision suffixes (`-2`, `-3`, …), never overwriting an existing conflict copy with different bytes. `list_captures` and `sync_capture_path` also skip `.conflict-` and `.thatthing-tmp-` files so conflict copies in `captures/` never overwrite live index rows.
- **F3 (`NoSilentLoss` — fixed):** `sync_once` re-reads `full_path` and recomputes `is_local_dirty` *after* `download_and_decrypt(...).await`, preserving any local edit or delete made during the download by routing the remote version to a unique conflict copy instead of overwriting disk.
- **F4 (`NoSilentLoss`, Postgres — fixed):** `PostgresMetadataStore::commit_entry` (`crates/server/src/store.rs:447`) locks the parent `vaults` row (`SELECT latest_rev FROM vaults WHERE vault_id = $1 FOR UPDATE`) before querying `entries` (and explicitly calls `tx.rollback().await?` on `Conflict`), strictly serializing concurrent creates on new paths; `pull_changes` (`store.rs:393`) runs in a `REPEATABLE READ READ ONLY` transaction.
- **F5 (`NoBlindOverwrite` — fixed):** The push loop computes `plaintext_hash = blake3_hex(&plaintext)` directly from the exact bytes read for encryption, re-checks `unchanged`, skips `NotFound` cleanly, and the delete loop re-checks `!full_path.exists()` before sending tombstones.

## Coverage

| Model (`tla/ThatThingSync.tla`) | Code |
|---|---|
| `server`, `latestRev` | `entries` / `vaults` tables, `crates/server/src/store.rs:48-79` |
| `saved`, `mem` (`cursor`, `files`) | `LocalSyncState`, `TrackedFile`, `crates/sync/src/lib.rs:18-32`; `load_state`/`save_state` (atomic) `:55-67` |
| `disk`, `ccopy` | vault files; `write_conflict_copy` / `make_conflict_rel_path` `crates/sync/src/lib.rs:596-718` |
| `StartSync` | `sync_once` `lib.rs:144` |
| `Pull` | `lib.rs:173-185` → `changes` `crates/server/src/lib.rs:197-209` → `pull_changes` `store.rs:144-185` (Postgres `:393-435`) |
| `ApplyEntry`, `Dirty` | pull loop `lib.rs:187-251`, `is_local_dirty` `:564-571`, cursor from `latest_rev` `:309` |
| `ApplyWrite` | post-download re-read & write/conflict `lib.rs:253-308` |
| `Scan` | `scan_syncable_files` `lib.rs:312`, `:532-561` |
| `PushNext` | push loop with fresh `blake3_hex(&plaintext)` `lib.rs:313-381` |
| `DelNext` | delete loop with fresh `exists()` check `lib.rs:438-478` |
| `CommitSqlite`, `IsConflict`, `WriteRow` | `commit` `crates/server/src/lib.rs:174-189` → `SqliteMetadataStore::commit_entry` `store.rs:187-283`; client handling `lib.rs:383-434`, `:464-477` |
| `OnConflict` | `lib.rs:398-433` (push, including tombstone handling), `:464` (delete) |
| `PgCheck`, `PgWrite` | `PostgresMetadataStore::commit_entry` with `vaults ... FOR UPDATE` `store.rs:437-533` |
| `Save` | atomic `save_state` `lib.rs:480-483` |
| `Crash` | any `?` on a network call or a process kill before `save_state` |
| wire types | `SyncEntryMeta`, `PullChangesResponse`, `PushCommitRequest`, `PushCommitResponse` in `crates/protocol/src/lib.rs:549-585` |

## Scope and assumptions

- Bounds are in each `.cfg`. A pass means no violation within those bounds, not for every number of devices, files, or saves.
- One step is client code between two `.await`s, or one whole SQLite `commit_entry` (it holds a Mutex). A save that lands inside a sub-millisecond gap with no await (for example between `fs::read` and `atomic_write_bytes`) is not modeled.
- File contents are version numbers, and `plaintext_hash` is the version. Two saves never produce identical bytes. Blob upload and the push-conflict `download_and_decrypt` await (`lib.rs:400-409`) are folded into the commit step: orphan blobs are harmless, remote blobs are content-addressed/immutable, `write_conflict_copy` never touches the live vault path, and a crash mid-download leaves state unchanged just like a crash before commit. Encryption, AAD, auth, registration, SSE events, reindexing and the `thatthing.toml` skip are not modeled.
- Users never delete or edit `*.conflict-*` files.
- Postgres `pull_changes` runs in a `REPEATABLE READ READ ONLY` transaction, so `latest_rev` and `entries` come from a single consistent snapshot.
- In `crates/cli/src/main.rs`, `DaemonState::sync_lock` serializes the 15 s background sync loop and manual `POST /api/sync` on the same device.
- Only safety properties are checked. Eventual convergence (liveness) is not.

## When the check fails

1. Retell the trace (via `/statechart`) as steps in `sync_once` / `commit_entry`, with file:line for each.
2. For each step, ask: can the real code take this step in this state? If yes, it is a real bug. Report it with the trace, and do not change product code unless the user asks.
3. If some step is impossible in the code, the model is wrong. Fix the model to match the code, cite the line, and rerun. Never weaken a property, or shrink bounds to hide a trace, just to get a pass.
4. A new failure on any config means the change introduced a regression. Treat it as a new finding.

## When the code changes on purpose

1. Diff `crates/sync/src/lib.rs`, `crates/server/src/lib.rs`, `crates/server/src/store.rs`, and `crates/protocol/src/lib.rs`. If nothing in the coverage table changed, the model still holds. Just rerun.
2. Otherwise, update the matching actions in `ThatThingSync.tla` so each step mirrors the new code, and update the file:line citations here and in the spec comments.
3. Rerun. Prove the check still bites: make a scratch break (for example, disable `IsConflict`), see `sqlite_occ` fail with `NoBlindOverwrite`, then revert.
4. Only after the model matches the new code, confirm `run-tlc.sh` exits 0 across all configs.

Scratch break confirmed against the fixed protocol: setting `IsConflict(row, r) == FALSE` fails `sqlite_occ` with `NoBlindOverwrite` in 1 s.

For bringing this verification back in line after changes that skipped it, use `/maintain-formal-verification-skill`.

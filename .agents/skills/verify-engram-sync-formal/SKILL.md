---
name: verify-engram-sync-formal
description: "Model-check Engram's E2EE multi-device sync protocol (SyncEngine::sync_once in crates/sync, commit_entry/pull_changes in crates/server) with TLA+/TLC across every interleaving of two devices, crashes, retries and concurrent edits. Use before and after any change to crates/sync/src/lib.rs, crates/server/src/lib.rs, crates/server/src/store.rs, or the sync types in crates/protocol/src/lib.rs, and whenever someone asks whether sync can lose, overwrite, or skip a user's notes or captures."
---

# Verify Engram sync with TLA+

Engram's promise: a capture saved on one device shows up on the others, and no device's version is ever silently lost or overwritten. Tests run one schedule of events. This check runs all of them, within small bounds: two devices (`mac`, `phone`), one or two vault files, a few saves, one user delete, and one crash or network error at any point in `sync_once`.

`tla/EngramSync.tla` is a model of the real code. Each action is one await-delimited block of `sync_once` or one server call. `run-tlc.sh` runs TLC on every `tla/*.cfg` and compares each result with the expected result in the config's first line.

## When to use

Run it when a diff touches any covered function below. That includes changes to `base_rev` handling, `last_synced_rev`, `local_dirty`, conflict-copy naming, the order of pull/push/delete, when `save_state` runs, or the SQL in `commit_entry` / `pull_changes`. Run it before the change, to see the baseline, and after.

## Run it

```bash
.agents/skills/verify-engram-sync-formal/run-tlc.sh            # all configs, ~45 s
.agents/skills/verify-engram-sync-formal/run-tlc.sh sqlite_occ  # one config
```

It exits 0 when every config gives its expected result. Full TLC output and counterexample traces go to `$TLC_OUT` (default: a new temp dir, printed at the end). Delete that dir when you are done. Tool versions are pinned and SHA-256 checked: `tla2tools.jar` v1.7.4 (TLC 2.19). Java comes from `$ENGRAM_TLC_JAVA`, then a working `java` on PATH, then a pinned Temurin 21.0.9+10 JRE that the script downloads into `~/.cache/engram-formal` (macOS arm64 only). On this Mac `/usr/bin/java` is only a stub, so the script uses the cached JRE.

Read every TLC result with the `/statechart` skill. For a violation, it shows the shortest counterexample path in plain words. For a pass, it draws how the system moves between states. Retell any counterexample in the code's terms (which device, which `sync_once` step, which file:line) before you act on it.

## Properties

| Property (in `EngramSync.tla`) | Plain meaning | Harm if broken |
|---|---|---|
| `NoBlindOverwrite` | The server replaces a stored version only when the pushing device holds it: the pushed content builds on it, the device has it as a conflict copy, or its user deleted it. A stale push comes back as `Conflict`. | Another device's edit disappears from the server without anyone seeing it. |
| `RevsUnique`, `RevsMonotonic` | `vaults.latest_rev` never goes down. Every row write gets a fresh rev, larger than the row's old rev and equal to the new `latest_rev`. | Pulls by `rev > since_rev` miss or repeat changes. |
| `NoSkippedRevision` | When a device has saved `last_synced_rev = c`, it has applied every server row with `rev <= c`. | That row is never pulled again, so the device never sees that capture or edit. |
| `NoSilentLoss` | Every version any user saved still exists somewhere a user can find it (a vault file, a `*.conflict-<dev>.*` copy, or the server row), or a later version built on it does, or a user deleted it on purpose. | A note or capture is gone from every device and the server, and nothing tells the user. |

## Expected results at sync commit `b022b93`

| Config | Backend, bounds | Expected |
|---|---|---|
| `sqlite_occ` | SQLite; 1 path, 3 saves, 1 delete, 1 crash, rev ≤ 5; no saves while a sync is in flight | PASS: `TypeOK RevsUnique NoBlindOverwrite RevsMonotonic` |
| `sqlite_2paths` | SQLite; 2 paths, 2 saves, 1 delete, 1 crash, rev ≤ 4; no saves while a sync is in flight | PASS: the above plus `NoSilentLoss` |
| `f1_cursor_skip` | SQLite; 2 paths, 2 saves | FAIL `NoSkippedRevision` (finding F1) |
| `f2_conflict_copy_overwrite` | SQLite; 1 path, 3 saves, 1 delete, 1 crash | FAIL `NoSilentLoss` (F2) |
| `f3_save_during_download` | SQLite; saves allowed during sync | FAIL `NoSilentLoss` (F3) |
| `f4_postgres_new_row_race` | Postgres; 1 path, 2 saves | FAIL `NoSilentLoss` (F4) |
| `f5_push_hash_race` | SQLite; saves allowed during sync | FAIL `NoBlindOverwrite` (F5) |

The `f*` configs are real bugs in the current code, not modeling errors. Each one stays an expected failure until the code is fixed. When a fix lands, its config should flip to PASS (the script then prints `UNEXPECTED`). Confirm the fix, then change that config's first line to `\* Expected: PASS`.

### Findings (current code)

**F1. A push moves the cursor past other devices' changes.** After its own commit, `sync_once` sets `last_synced_rev = max(last_synced_rev, entry.rev)` (`crates/sync/src/lib.rs:362`, and likewise `:403` after a push conflict and `:438` after a delete). Counterexample: mac saves `rules/AGENTS.md`, phone saves `captures/a.md`. Both pull (nothing yet) and scan. mac commits rev 1. phone commits rev 2, sets its cursor to 2 and saves state. phone has never applied rev 1, and `pull_changes` returns only `rev > 2` (`crates/server/src/store.rs:157`). So mac's file never reaches the phone until someone changes it again. Scratch check: with those three lines removed, `f1_cursor_skip` passes.

**F2. Conflict copies overwrite each other.** `make_conflict_rel_path` names a copy only by path and writer device (`crates/sync/src/lib.rs:534`). `fs::write` replaces any earlier copy (`:258`, `:389`), and copies are never synced (`:522`). Counterexample (4 saves, no crash): mac saves v1 and pushes it (rev 1). phone saves v2 offline, pulls rev 1, keeps v1 as `AGENTS.conflict-mac.md`, and pushes v2 over it (rev 2). mac pulls v2. mac saves v3 and phone saves v4. mac pushes v3, then phone pulls it as a conflict and writes `AGENTS.conflict-mac.md` = v3. v1 is now gone everywhere. TLC's shortest trace under the config's bounds uses a crash or a user delete to make phone look dirty with only 3 saves. The mechanism is the same.

**F3. A save during a pull download is overwritten.** `local_dirty` is computed before `download_and_decrypt(...).await` (`crates/sync/src/lib.rs:196`, `:240`). After the await, `fs::write(&full_path, …)` (`:278`) replaces whatever is on disk by then. If the user saves during that download, their unsynced edit is lost. The daemon runs `sync_once` every 15 s (`crates/cli/src/main.rs:737`), so saves during a sync are routine.

**F4. Postgres lets two devices create the same new path, and the second create silently wins.** `SELECT … FOR UPDATE` (`crates/server/src/store.rs:437-444`) locks nothing when the row does not exist yet. Two `commit_entry` transactions can both pass the check. The second `INSERT … ON CONFLICT DO UPDATE` (`:472-500`) then replaces the first, and both devices get `Committed`. The first device later pulls the second version, sees itself as clean, and overwrites its own file. Its version is gone. SQLite is safe here because `commit_entry` holds `self.conn.lock()` for the whole call (`:192`).

**F5. A push can send a stale hash with fresh bytes.** `plaintext_hash` comes from `scan_syncable_files()` (`crates/sync/src/lib.rs:298`), but the bytes come from a later `fs::read` (`:310`). If the user saves in between, the server row's `plaintext_hash` does not match its blob. Other devices then take the "already identical" shortcut (`:224`) or pass the server's equal-hash check (`store.rs:221`), and a stale push can replace newer content. The data usually comes back, because the first device keeps re-pushing. This config shows the blind overwrite only.

Also modeled, no violation found: a push that gets `Conflict` against a tombstone (`deleted`, `blob_key = ""`) fails in `download_and_decrypt` and aborts the cycle without `save_state` (`lib.rs:374-383`). A delete push that gets `Conflict` is ignored (`lib.rs:436`). Both recover on the next cycle.

## Coverage (sync commit `b022b93`)

| Model (`tla/EngramSync.tla`) | Code |
|---|---|
| `server`, `latestRev` | `entries` / `vaults` tables, `crates/server/src/store.rs:48-79` |
| `saved`, `mem` (`cursor`, `files`) | `LocalSyncState`, `TrackedFile`, `crates/sync/src/lib.rs:17-31`; `load_state`/`save_state` `:54-68` |
| `disk`, `ccopy` | vault files; `make_conflict_rel_path` `crates/sync/src/lib.rs:534-553` |
| `StartSync` | `sync_once` `lib.rs:163` |
| `Pull` | `lib.rs:170-182` → `changes` `crates/server/src/lib.rs:197-209` → `pull_changes` `store.rs:144-185` (Postgres `:393-428`) |
| `ApplyEntry`, `Dirty` | pull loop `lib.rs:185-249`, cursor from `latest_rev` `:295` |
| `ApplyWrite` | after the download await, `lib.rs:251-293` |
| `Scan` | `scan_syncable_files` `lib.rs:298`, `:502-531` |
| `PushNext` | push loop `lib.rs:299-336` |
| `DelNext` | delete loop `lib.rs:408-435` |
| `CommitSqlite`, `IsConflict`, `WriteRow` | `commit` `crates/server/src/lib.rs:174-189` → `SqliteMetadataStore::commit_entry` `store.rs:187-283`; client handling `lib.rs:359-405`, `:436-448` |
| `OnConflict` | `lib.rs:373-404` (push), `:436` (delete) |
| `PgCheck`, `PgWrite` | `PostgresMetadataStore::commit_entry` `store.rs:430-517` |
| `Save` | `lib.rs:451-453` |
| `Crash` | any `?` on a network call or a process kill before `save_state` |
| wire types | `SyncEntryMeta`, `PullChangesResponse`, `PushCommitRequest`, `PushCommitResponse` in `crates/protocol/src/lib.rs:549-585` |

## Scope and assumptions

- Bounds are in each `.cfg`. A pass means no violation within those bounds, not for every number of devices, files, or saves.
- One step is client code between two `.await`s, or one whole SQLite `commit_entry` (it holds a Mutex). A save that lands inside a sub-millisecond gap with no await (for example between `fs::read` at `:192` and `remove_file` at `:205`) is not modeled.
- File contents are version numbers, and `plaintext_hash` is the version. Two saves never produce identical bytes. Blob upload (`:317-336`) is folded into the commit step, since an orphan blob is harmless. Encryption, AAD, auth, registration, SSE events, reindexing and the `engram.toml` skip are not modeled.
- Users never delete or edit `*.conflict-*` files.
- The Postgres `pull_changes` runs two queries without a transaction. It is modeled as atomic. That is safe because `latest_rev` is read before the entries, and commits are serialized on the `vaults` row.
- Not modeled: two `sync_once` runs at once on the same device. The daemon's 15 s loop (`crates/cli/src/main.rs:737`) and the manual sync handler (`:1294`) share no lock. That is the next target worth modeling.
- Only safety properties are checked. Eventual convergence (liveness) is not.

## When the check fails

1. Retell the trace (via `/statechart`) as steps in `sync_once` / `commit_entry`, with file:line for each.
2. For each step, ask: can the real code take this step in this state? If yes, it is a real bug. Report it with the trace, and do not change product code unless the user asks.
3. If some step is impossible in the code, the model is wrong. Fix the model to match the code, cite the line, and rerun. Never weaken a property, or shrink bounds to hide a trace, just to get a pass.
4. A new failure on a `PASS` config, or a different property failing on an `f*` config, means the change introduced a new behavior. Treat it as a new finding.

## When the code changes on purpose

1. `git diff b022b93 -- crates/sync/src/lib.rs crates/server/src/lib.rs crates/server/src/store.rs crates/protocol/src/lib.rs`. If nothing in the coverage table changed, the model still holds. Just rerun.
2. Otherwise, update the matching actions in `EngramSync.tla` so each step mirrors the new code, and update the file:line citations here and in the spec comments.
3. Rerun. Prove the check still bites: make a scratch break in the real code (for example, drop `server_entry.rev != req.base_rev` in `store.rs:221`, which `sqlite_occ` must catch as `NoBlindOverwrite`), mirror it in the model, see it fail, then revert both with `git checkout`.
4. Only after the model matches the new code, move the sync commit in this file (heading and coverage table) to the new `git rev-parse --short HEAD`.

Verification last confirmed against the code at commit `b022b93`. Scratch breaks that were caught: removing the `base_rev` comparison (`store.rs:221`) gives `NoBlindOverwrite` in `sqlite_occ` and `sqlite_2paths`. Dropping the `+ 1` in `UPDATE vaults SET latest_rev = latest_rev + 1` (`store.rs:228`) gives `RevsMonotonic`. Removing the three cursor advances (`lib.rs:362`, `:403`, `:438`) turns `f1_cursor_skip` into a PASS.

For bringing this verification back in line after changes that skipped it, use `/maintain-formal-verification-skill`.

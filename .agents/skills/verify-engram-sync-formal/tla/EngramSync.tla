----------------------------- MODULE EngramSync -----------------------------
(***************************************************************************)
(* Model of Engram's E2EE multi-device sync at commit b022b93.             *)
(*                                                                         *)
(*   client  crates/sync/src/lib.rs     SyncEngine::sync_once (141-469)    *)
(*   server  crates/server/src/lib.rs   commit (174), changes (197)        *)
(*           crates/server/src/store.rs SqliteMetadataStore (144-283)      *)
(*                                      PostgresMetadataStore (393-517)    *)
(*   types   crates/protocol/src/lib.rs SyncEntryMeta (550),               *)
(*           PushCommitRequest (569), PushCommitResponse (582)             *)
(*                                                                         *)
(* Granularity: client code between two `.await` points is one step. The   *)
(* SQLite commit_entry holds a Mutex for the whole call, so it is one      *)
(* step. The Postgres commit_entry is two steps (row check, then write).   *)
(*                                                                         *)
(* File contents are version numbers 1..MaxVersions; 0 means "no file",    *)
(* and 0 is also the empty plaintext_hash a delete commit sends. A         *)
(* version's blake3 plaintext_hash is the version number itself (every     *)
(* user save is assumed to produce distinct bytes).                        *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
    Devices,          \* device_id values, e.g. {"mac", "phone"}
    PathOrder,        \* rel_path values in BTreeMap (sorted) order
    MaxVersions,      \* bound on user saves across all devices
    MaxDeletes,       \* bound on user file deletions
    MaxCrashes,       \* bound on crashes / network errors mid sync_once
    MaxRev,           \* bound on vaults.latest_rev (state constraint)
    EditsDuringSync,  \* TRUE: a user can save/delete while sync_once is in flight
    Backend           \* "sqlite" (SqliteMetadataStore) or "postgres"

Paths == {PathOrder[i] : i \in 1..Len(PathOrder)}

\* Path lists for the .cfg files (TLC configs cannot spell a sequence).
OnePath  == <<"rules/AGENTS.md">>
TwoPaths == <<"captures/a.md", "rules/AGENTS.md">>
None  == "none"

VARIABLES
    \* ---- server: store.rs `entries` and `vaults` tables ----
    server,      \* [Paths -> Entry]   one `entries` row per (vault_id, rel_path); rev = 0 means no row
    latestRev,   \* vaults.latest_rev
    pgLock,      \* [Paths -> Devices \cup {None}]  Postgres `FOR UPDATE` row lock (store.rs:439)
    \* ---- device disk: survives crashes ----
    disk,        \* [Devices -> [Paths -> version]]   the vault file at rel_path
    ccopy,       \* [Devices -> [Paths -> [Devices -> version]]]  <stem>.conflict-<dev>.<ext> (lib.rs:534)
    saved,       \* [Devices -> SyncState]   .engram sync_state_file written by save_state (lib.rs:61)
    \* ---- in-flight sync_once: lost on crash ----
    pc,          \* [Devices -> step label]
    mem,         \* [Devices -> SyncState]   `let mut state = self.load_state()` (lib.rs:163)
    pullBuf,     \* [Devices -> Seq(Entry with path)]  pull.entries still to apply
    pullLatest,  \* [Devices -> Nat]  pull.latest_rev
    pending,     \* [Devices -> record]  entry being downloaded + local_dirty computed before the await
    scanSnap,    \* [Devices -> [Paths -> version]]  disk_files = scan_syncable_files() (lib.rs:298)
    pushQ,       \* [Devices -> Seq(Paths)]  remaining disk_files to push (lib.rs:299)
    delQ,        \* [Devices -> Seq(Paths)]  tracked_paths for deletes (lib.rs:409)
    req,         \* [Devices -> PushCommitRequest in flight]
    \* ---- history, used only by the properties ----
    nextV,       \* next fresh version number
    parent,      \* [1..MaxVersions -> version]  what the file held when the user saved this version
    userDeleted, \* set of <<device, path, version>> the user deleted on purpose
    blind,       \* versions the server replaced although the pushing device never held them
    nDeletes, nCrashes

vars == <<server, latestRev, pgLock, disk, ccopy, saved, pc, mem, pullBuf, pullLatest,
          pending, scanSnap, pushQ, delQ, req, nextV, parent, userDeleted, blind,
          nDeletes, nCrashes>>

NoRow   == [rev |-> 0, hash |-> 0, blob |-> 0, deleted |-> FALSE, dev |-> None]
\* TrackedFile (lib.rs:26). has = FALSE means the path is not a key of state.files.
NoTrack == [has |-> FALSE, rev |-> 0, hash |-> 0, deleted |-> FALSE]
EmptyState == [cursor |-> 0, files |-> [p \in Paths |-> NoTrack]]
NoReq   == [path |-> None, base |-> 0, hash |-> 0, blob |-> 0, deleted |-> FALSE, from |-> "push"]
NoPend  == [e |-> NoRow, path |-> None, dirty |-> FALSE]

Max(a, b) == IF a > b THEN a ELSE b
Track(rev, hash, del) == [has |-> TRUE, rev |-> rev, hash |-> hash, deleted |-> del]

\* Ancestry of a version through user saves.
RECURSIVE AncOrSelf(_)
AncOrSelf(v) == IF v = 0 THEN {} ELSE {v} \cup AncOrSelf(parent[v])

\* Rows with rev > since, ORDER BY rev ASC (store.rs:155-158).
RECURSIVE SortByRev(_)
SortByRev(S) ==
    IF S = {} THEN << >>
    ELSE LET m == CHOOSE p \in S : \A q \in S : server[p].rev <= server[q].rev
         IN  << [path |-> m, rev |-> server[m].rev, hash |-> server[m].hash,
                 blob |-> server[m].blob, deleted |-> server[m].deleted,
                 dev |-> server[m].dev] >> \o SortByRev(S \ {m})

\* local_dirty (lib.rs:196-201). local = 0 is `local_hash == None`.
Dirty(local, t) ==
    CASE local /= 0 /\ t.has      -> local /= t.hash
      [] local /= 0 /\ ~t.has     -> TRUE
      [] local = 0  /\ t.has      -> ~t.deleted
      [] OTHER                    -> FALSE

\* Does device d hold version v of path p (in the content it pushes, a
\* conflict copy, or a file its user deleted)?
Holds(d, p, v, pushed) ==
    \/ v \in AncOrSelf(pushed)
    \/ \E w \in Devices : v \in AncOrSelf(ccopy[d][p][w])
    \/ \E x \in userDeleted : x[1] = d /\ x[2] = p /\ v \in AncOrSelf(x[3])

-----------------------------------------------------------------------------
Init ==
    /\ server = [p \in Paths |-> NoRow]
    /\ latestRev = 0
    /\ pgLock = [p \in Paths |-> None]
    /\ disk = [d \in Devices |-> [p \in Paths |-> 0]]
    /\ ccopy = [d \in Devices |-> [p \in Paths |-> [w \in Devices |-> 0]]]
    /\ saved = [d \in Devices |-> EmptyState]
    /\ pc = [d \in Devices |-> "idle"]
    /\ mem = [d \in Devices |-> EmptyState]
    /\ pullBuf = [d \in Devices |-> << >>]
    /\ pullLatest = [d \in Devices |-> 0]
    /\ pending = [d \in Devices |-> NoPend]
    /\ scanSnap = [d \in Devices |-> [p \in Paths |-> 0]]
    /\ pushQ = [d \in Devices |-> << >>]
    /\ delQ = [d \in Devices |-> << >>]
    /\ req = [d \in Devices |-> NoReq]
    /\ nextV = 1
    /\ parent = [v \in 1..MaxVersions |-> 0]
    /\ userDeleted = {}
    /\ blind = {}
    /\ nDeletes = 0
    /\ nCrashes = 0

ClientVars == <<mem, pullBuf, pullLatest, pending, scanSnap, pushQ, delQ, req>>
History    == <<nextV, parent, userDeleted, blind, nDeletes, nCrashes>>

-----------------------------------------------------------------------------
(* User actions: the Mac app / CLI write_capture, or an editor save.        *)
UserCanAct(d) == EditsDuringSync \/ pc[d] = "idle"

UserSave(d, p) ==
    /\ nextV <= MaxVersions /\ UserCanAct(d)
    /\ disk' = [disk EXCEPT ![d][p] = nextV]
    /\ parent' = [parent EXCEPT ![nextV] = disk[d][p]]
    /\ nextV' = nextV + 1
    /\ UNCHANGED <<server, latestRev, pgLock, ccopy, saved, pc, ClientVars,
                   userDeleted, blind, nDeletes, nCrashes>>

UserDelete(d, p) ==
    /\ disk[d][p] /= 0 /\ nDeletes < MaxDeletes /\ UserCanAct(d)
    /\ disk' = [disk EXCEPT ![d][p] = 0]
    /\ userDeleted' = userDeleted \cup {<<d, p, disk[d][p]>>}
    /\ nDeletes' = nDeletes + 1
    /\ UNCHANGED <<server, latestRev, pgLock, ccopy, saved, pc, ClientVars,
                   nextV, parent, blind, nCrashes>>

-----------------------------------------------------------------------------
(* sync_once, one step per await-delimited block.                          *)

\* lib.rs:163 `let mut state = self.load_state();`
StartSync(d) ==
    /\ pc[d] = "idle"
    /\ mem' = [mem EXCEPT ![d] = saved[d]]
    /\ pc' = [pc EXCEPT ![d] = "pull"]
    /\ UNCHANGED <<server, latestRev, pgLock, disk, ccopy, saved, pullBuf, pullLatest,
                   pending, scanSnap, pushQ, delQ, req, History>>

\* lib.rs:170-182 GET /v1/sync/changes?since_rev=last_synced_rev
\* -> store.rs:144-185 pull_changes (one step: SQLite holds the Mutex).
Pull(d) ==
    /\ pc[d] = "pull"
    /\ pullBuf' = [pullBuf EXCEPT ![d] =
                     SortByRev({p \in Paths : server[p].rev > mem[d].cursor})]
    /\ pullLatest' = [pullLatest EXCEPT ![d] = latestRev]
    /\ pc' = [pc EXCEPT ![d] = "apply"]
    /\ UNCHANGED <<server, latestRev, pgLock, disk, ccopy, saved, mem, pending,
                   scanSnap, pushQ, delQ, req, History>>

\* lib.rs:185-238 for each entry: read local file, compute local_dirty,
\* then the deleted branch (203-222) or the identical branch (224-237) run
\* without an await. Otherwise download_and_decrypt awaits (240-249).
\* When the buffer is empty: lib.rs:295 cursor := max(cursor, latest_rev).
ApplyEntry(d) ==
    /\ pc[d] = "apply"
    /\ IF pullBuf[d] = << >>
       THEN /\ mem' = [mem EXCEPT ![d].cursor = Max(@, pullLatest[d])]
            /\ pc' = [pc EXCEPT ![d] = "scan"]
            /\ UNCHANGED <<disk, pullBuf, pending>>
       ELSE LET e     == Head(pullBuf[d])
                p     == e.path
                local == disk[d][p]
                t     == mem[d].files[p]
                dirty == Dirty(local, t)
            IN
            IF e.deleted THEN
                 \* lib.rs:203-221
                 /\ disk' = IF ~dirty /\ local /= 0
                            THEN [disk EXCEPT ![d][p] = 0] ELSE disk
                 /\ mem' = [mem EXCEPT ![d].files[p] = Track(e.rev, e.hash, TRUE),
                                       ![d].cursor = Max(@, e.rev)]
                 /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<pc, pending>>
            ELSE IF local /= 0 /\ local = e.hash THEN
                 \* lib.rs:224-236 "Already identical locally"
                 /\ mem' = [mem EXCEPT ![d].files[p] = Track(e.rev, e.hash, FALSE),
                                       ![d].cursor = Max(@, e.rev)]
                 /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<disk, pc, pending>>
            ELSE
                 \* lib.rs:240 await download_and_decrypt; local_dirty is already fixed.
                 /\ pending' = [pending EXCEPT ![d] = [e |-> e, path |-> p, dirty |-> dirty]]
                 /\ pc' = [pc EXCEPT ![d] = "applyWrite"]
                 /\ UNCHANGED <<disk, mem, pullBuf>>
    /\ UNCHANGED <<server, latestRev, pgLock, ccopy, saved, pullLatest, scanSnap,
                   pushQ, delQ, req, History>>

\* lib.rs:251-293 after the download returns.
ApplyWrite(d) ==
    /\ pc[d] = "applyWrite"
    /\ LET e == pending[d].e
           p == pending[d].path
       IN /\ IF pending[d].dirty
             THEN \* lib.rs:251-273 conflict copy named after entry.device_id
                  /\ ccopy' = [ccopy EXCEPT ![d][p][e.dev] = e.blob]
                  /\ UNCHANGED disk
             ELSE \* lib.rs:274-291 fs::write(full_path, plaintext)
                  /\ disk' = [disk EXCEPT ![d][p] = e.blob]
                  /\ UNCHANGED ccopy
          /\ mem' = [mem EXCEPT ![d].files[p] = Track(e.rev, e.hash, FALSE),
                                ![d].cursor = Max(@, e.rev)]
    /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
    /\ pending' = [pending EXCEPT ![d] = NoPend]
    /\ pc' = [pc EXCEPT ![d] = "apply"]
    /\ UNCHANGED <<server, latestRev, pgLock, saved, pullLatest, scanSnap, pushQ, delQ,
                   req, History>>

\* lib.rs:298 let disk_files = self.scan_syncable_files();
Scan(d) ==
    /\ pc[d] = "scan"
    /\ scanSnap' = [scanSnap EXCEPT ![d] = disk[d]]
    /\ pushQ' = [pushQ EXCEPT ![d] =
                   SelectSeq(PathOrder, LAMBDA p : disk[d][p] /= 0)]
    /\ pc' = [pc EXCEPT ![d] = "push"]
    /\ UNCHANGED <<server, latestRev, pgLock, disk, ccopy, saved, mem, pullBuf,
                   pullLatest, pending, delQ, req, History>>

\* lib.rs:299-336 for each scanned file: skip if unchanged (301-306), else
\* base_rev (308), fs::read (310; `?` aborts if the file is gone), upload.
\* The hash sent is the one from the scan, the blob is what fs::read returned.
\* At the end of the loop: lib.rs:409 tracked_paths = state.files.keys().
PushNext(d) ==
    /\ pc[d] = "push"
    /\ IF pushQ[d] = << >>
       THEN /\ delQ' = [delQ EXCEPT ![d] =
                          SelectSeq(PathOrder, LAMBDA p : mem[d].files[p].has)]
            /\ pc' = [pc EXCEPT ![d] = "del"]
            /\ UNCHANGED <<pushQ, req>>
       ELSE LET p == Head(pushQ[d])
                t == mem[d].files[p]
                h == scanSnap[d][p]
            IN
            IF t.has /\ ~t.deleted /\ t.hash = h THEN
                 /\ pushQ' = [pushQ EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<pc, req, delQ>>
            ELSE IF disk[d][p] = 0 THEN
                 \* fs::read(&full_path)? fails -> sync_once returns Err, no save_state
                 /\ pc' = [pc EXCEPT ![d] = "idle"]
                 /\ UNCHANGED <<pushQ, req, delQ>>
            ELSE
                 /\ req' = [req EXCEPT ![d] =
                              [path |-> p, base |-> IF t.has THEN t.rev ELSE 0,
                               hash |-> h, blob |-> disk[d][p], deleted |-> FALSE,
                               from |-> "push"]]
                 /\ pushQ' = [pushQ EXCEPT ![d] = Tail(@)]
                 /\ pc' = [pc EXCEPT ![d] = "commit"]
                 /\ UNCHANGED delQ
    /\ UNCHANGED <<server, latestRev, pgLock, disk, ccopy, saved, mem, pullBuf, pullLatest,
                   pending, scanSnap, History>>

\* lib.rs:410-435 for each tracked path that is not deleted and not in
\* disk_files (the scan snapshot), POST a delete commit with base_rev = t.rev.
\* Then lib.rs:451-453 save_state.
DelNext(d) ==
    /\ pc[d] = "del"
    /\ IF delQ[d] = << >>
       THEN /\ pc' = [pc EXCEPT ![d] = "save"]
            /\ UNCHANGED <<delQ, req>>
       ELSE LET p == Head(delQ[d])
                t == mem[d].files[p]
            IN
            IF ~t.has \/ t.deleted \/ scanSnap[d][p] /= 0 THEN
                 /\ delQ' = [delQ EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<pc, req>>
            ELSE
                 /\ req' = [req EXCEPT ![d] =
                              [path |-> p, base |-> t.rev, hash |-> 0, blob |-> 0,
                               deleted |-> TRUE, from |-> "del"]]
                 /\ delQ' = [delQ EXCEPT ![d] = Tail(@)]
                 /\ pc' = [pc EXCEPT ![d] = "commit"]
    /\ UNCHANGED <<server, latestRev, pgLock, disk, ccopy, saved, mem, pullBuf,
                   pullLatest, pending, scanSnap, pushQ, History>>

\* store.rs:220-224 / 458-461 conflict test.
IsConflict(row, r) == row.rev /= 0 /\ row.rev /= r.base /\ row.hash /= r.hash

\* store.rs:227-282 / 464-516: latest_rev + 1, upsert the row, Committed.
\* Client side lib.rs:360-371 (push) or 436-448 (delete).
WriteRow(d) ==
    LET r   == req[d]
        p   == r.path
        row == server[p]
        new == latestRev + 1
    IN /\ server' = [server EXCEPT ![p] =
                       [rev |-> new, hash |-> r.hash, blob |-> r.blob,
                        deleted |-> r.deleted, dev |-> d]]
       /\ latestRev' = new
       /\ blind' = IF row.rev /= 0 /\ ~row.deleted /\ ~Holds(d, p, row.blob, r.blob)
                   THEN blind \cup {row.blob} ELSE blind
       /\ mem' = [mem EXCEPT ![d].files[p] = Track(new, r.hash, r.deleted),
                             ![d].cursor = Max(@, new)]
       /\ pc' = [pc EXCEPT ![d] = r.from]

\* Client handling of PushCommitResponse::Conflict.
\*   push:   lib.rs:373-404 download server_entry.blob_key, write
\*           <stem>.conflict-<server_entry.device_id>, adopt the server rev.
\*           A tombstone row has blob_key "" so the download fails and the
\*           `?` aborts sync_once without save_state.
\*   delete: lib.rs:436 only matches Committed, so a Conflict is ignored.
OnConflict(d, row) ==
    LET r == req[d]
        p == r.path
    IN IF r.from = "del" THEN
            /\ pc' = [pc EXCEPT ![d] = "del"]
            /\ UNCHANGED <<ccopy, mem>>
       ELSE IF row.deleted THEN
            /\ pc' = [pc EXCEPT ![d] = "idle"]
            /\ UNCHANGED <<ccopy, mem>>
       ELSE
            /\ ccopy' = [ccopy EXCEPT ![d][p][row.dev] = row.blob]
            /\ mem' = [mem EXCEPT ![d].files[p] = Track(row.rev, row.hash, row.deleted),
                                  ![d].cursor = Max(@, row.rev)]
            /\ pc' = [pc EXCEPT ![d] = "push"]

\* SQLite: the whole commit_entry runs under self.conn.lock() (store.rs:192-268).
CommitSqlite(d) ==
    /\ Backend = "sqlite" /\ pc[d] = "commit"
    /\ LET row == server[req[d].path] IN
       IF IsConflict(row, req[d])
       THEN /\ OnConflict(d, row)
            /\ UNCHANGED <<server, latestRev, blind>>
       ELSE /\ WriteRow(d)
            /\ UNCHANGED ccopy
    /\ UNCHANGED <<pgLock, disk, saved, pullBuf, pullLatest, pending, scanSnap, pushQ,
                   delQ, req, nextV, parent, userDeleted, nDeletes, nCrashes>>

\* Postgres step 1: SELECT ... FOR UPDATE (store.rs:437-462). A missing row
\* takes no lock, so two transactions can both pass the check for a new path.
PgCheck(d) ==
    /\ Backend = "postgres" /\ pc[d] = "commit"
    /\ LET p   == req[d].path
           row == server[p]
       IN /\ ~(row.rev /= 0 /\ pgLock[p] \notin {None, d})   \* blocks on the row lock
          /\ IF IsConflict(row, req[d])
             THEN /\ OnConflict(d, row)
                  /\ UNCHANGED pgLock
             ELSE /\ pgLock' = IF row.rev /= 0 THEN [pgLock EXCEPT ![p] = d] ELSE pgLock
                  /\ pc' = [pc EXCEPT ![d] = "pgWrite"]
                  /\ UNCHANGED <<ccopy, mem>>
    /\ UNCHANGED <<server, latestRev, disk, saved, pullBuf, pullLatest, pending, scanSnap,
                   pushQ, delQ, req, History>>

\* Postgres step 2: UPDATE vaults ... RETURNING latest_rev, then
\* INSERT ... ON CONFLICT DO UPDATE (store.rs:464-502). No re-check.
PgWrite(d) ==
    /\ Backend = "postgres" /\ pc[d] = "pgWrite"
    /\ WriteRow(d)
    /\ pgLock' = [p \in Paths |-> IF pgLock[p] = d THEN None ELSE pgLock[p]]
    /\ UNCHANGED <<disk, ccopy, saved, pullBuf, pullLatest, pending, scanSnap, pushQ,
                   delQ, req, nextV, parent, userDeleted, nDeletes, nCrashes>>

\* lib.rs:451-453 state.last_sync_at = now; self.save_state(&state)?
Save(d) ==
    /\ pc[d] = "save"
    /\ saved' = [saved EXCEPT ![d] = mem[d]]
    /\ pc' = [pc EXCEPT ![d] = "idle"]
    /\ UNCHANGED <<server, latestRev, pgLock, disk, ccopy, mem, pullBuf, pullLatest,
                   pending, scanSnap, pushQ, delQ, req, History>>

\* Process killed, or any `?` on a network call returns Err before
\* save_state. In-memory state is dropped; disk, conflict copies and the
\* server keep whatever was already written. An open Postgres transaction
\* is rolled back.
Crash(d) ==
    /\ pc[d] /= "idle" /\ nCrashes < MaxCrashes
    /\ pc' = [pc EXCEPT ![d] = "idle"]
    /\ pgLock' = [p \in Paths |-> IF pgLock[p] = d THEN None ELSE pgLock[p]]
    /\ nCrashes' = nCrashes + 1
    /\ UNCHANGED <<server, latestRev, disk, ccopy, saved, ClientVars,
                   nextV, parent, userDeleted, blind, nDeletes>>

Next ==
    \E d \in Devices :
        \/ \E p \in Paths : UserSave(d, p) \/ UserDelete(d, p)
        \/ StartSync(d) \/ Pull(d) \/ ApplyEntry(d) \/ ApplyWrite(d) \/ Scan(d)
        \/ PushNext(d) \/ DelNext(d) \/ CommitSqlite(d) \/ PgCheck(d) \/ PgWrite(d)
        \/ Save(d) \/ Crash(d)

Spec == Init /\ [][Next]_vars

StateBound == latestRev <= MaxRev

\* Fingerprint view: the in-memory sync_once buffers of an idle device are
\* dead (StartSync reloads them), so leave them out of the state hash.
Live(d) == IF pc[d] = "idle" THEN << >>
           ELSE <<mem[d], pullBuf[d], pullLatest[d], pending[d], scanSnap[d],
                  pushQ[d], delQ[d], req[d]>>
View == <<server, latestRev, pgLock, disk, ccopy, saved, pc, [d \in Devices |-> Live(d)],
          nextV, parent, userDeleted, blind, nDeletes, nCrashes>>

-----------------------------------------------------------------------------
(* Properties                                                              *)

TypeOK ==
    /\ latestRev \in Nat
    /\ \A p \in Paths : server[p].rev \in 0..latestRev
    /\ \A d \in Devices : pc[d] \in {"idle", "pull", "apply", "applyWrite", "scan",
                                     "push", "del", "commit", "pgWrite", "save"}

\* Monotonic server revisions: every committed row has a distinct rev no
\* greater than vaults.latest_rev.
RevsUnique ==
    \A p, q \in Paths : p /= q /\ server[p].rev /= 0 => server[p].rev /= server[q].rev

\* latest_rev never goes back, and every row write takes a fresh rev that
\* is larger than the row's old rev and equal to the new latest_rev.
RevsMonotonic ==
    [][ /\ latestRev' >= latestRev
        /\ \A p \in Paths : server'[p] /= server[p] =>
              /\ server'[p].rev > server[p].rev
              /\ server'[p].rev = latestRev' ]_vars

\* Optimistic concurrency: the server only replaces a stored version when
\* the pushing device holds it (built on it, has it as a conflict copy, or
\* deleted it on purpose). A stale push must come back as Conflict.
NoBlindOverwrite == blind = {}

\* Cursor soundness: once a device saved last_synced_rev = c, it has applied
\* every server row with rev <= c. Otherwise `rev > since_rev` (store.rs:157)
\* never returns that row to it again.
NoSkippedRevision ==
    \A d \in Devices, p \in Paths :
        (server[p].rev /= 0 /\ server[p].rev <= saved[d].cursor)
            => (saved[d].files[p].has /\ saved[d].files[p].rev >= server[p].rev)

\* No silent data loss: every version any user ever saved still exists
\* somewhere a user can find it (a vault file, a conflict copy, or the
\* server row), or a version built on it does, or a user deleted it.
Kept ==
    ({disk[d][p] : d \in Devices, p \in Paths}
     \cup {ccopy[d][p][w] : d \in Devices, p \in Paths, w \in Devices}
     \cup {server[p].blob : p \in {q \in Paths : ~server[q].deleted}}
     \cup {x[3] : x \in userDeleted}) \ {0}

NoSilentLoss ==
    \A v \in 1..(nextV - 1) : \E x \in Kept : v \in AncOrSelf(x)
=============================================================================

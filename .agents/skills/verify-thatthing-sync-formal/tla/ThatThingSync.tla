----------------------------- MODULE ThatThingSync -----------------------------
(***************************************************************************)
(* Model of That Thing's E2EE multi-device sync protocol (F1–F7 fixed).        *)
(*                                                                         *)
(*   client  crates/sync/src/lib.rs     SyncEngine::sync_once              *)
(*   server  crates/server/src/lib.rs   commit, changes                    *)
(*           crates/server/src/store.rs SqliteMetadataStore                *)
(*                                      PostgresMetadataStore              *)
(*   types   crates/protocol/src/lib.rs SyncEntryMeta, PushCommitRequest,  *)
(*                                      PushCommitResponse                 *)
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
    server,          \* [Paths -> Entry]   one `entries` row per (vault_id, rel_path); rev = 0 means no row
    latestRev,       \* vaults.latest_rev
    pgVaultLock,     \* Devices \cup {None}  Postgres `SELECT ... FROM vaults ... FOR UPDATE` (store.rs)
    \* ---- device disk: survives crashes ----
    disk,            \* [Devices -> [Paths -> version]]   the vault file at rel_path
    ccopy,           \* [Devices -> [Paths -> SUBSET (1..MaxVersions)]]  unique conflict copies (write_conflict_copy)
    saved,           \* [Devices -> SyncState]   .thatthing sync_state_file written by save_state
    \* ---- in-flight sync_once: lost on crash ----
    pc,              \* [Devices -> step label]
    mem,             \* [Devices -> SyncState]   `let mut state = self.load_state()`
    pullBuf,         \* [Devices -> Seq(Entry with path)]  pull.entries still to apply
    pullLatest,      \* [Devices -> Nat]  pull.latest_rev
    pending,         \* [Devices -> record]  entry being downloaded across download_and_decrypt().await
    scanSnap,        \* [Devices -> [Paths -> version]]  disk_files = scan_syncable_files_cached()
    pushQ,           \* [Devices -> Seq(Paths)]  remaining disk_files to push
    delQ,            \* [Devices -> Seq(Paths)]  tracked_paths for deletes
    req,             \* [Devices -> PushCommitRequest in flight]
    \* ---- history, used only by the properties ----
    nextV,           \* next fresh version number
    parent,          \* [1..MaxVersions -> version]  what the file held when the user saved this version
    userDeleted,     \* set of <<device, path, version>> the user deleted on purpose
    blind,           \* versions the server replaced although the pushing device never held them
    staleRollback,   \* server replaced v with a strict ancestor of v (F6)
    wipedRemoteEdit, \* tombstone deleted a remote version this device never deleted (F7)
    nDeletes, nCrashes

vars == <<server, latestRev, pgVaultLock, disk, ccopy, saved, pc, mem, pullBuf, pullLatest,
          pending, scanSnap, pushQ, delQ, req, nextV, parent, userDeleted, blind,
          staleRollback, wipedRemoteEdit, nDeletes, nCrashes>>

NoRow   == [rev |-> 0, hash |-> 0, blob |-> 0, deleted |-> FALSE, dev |-> None]
\* TrackedFile (lib.rs). has = FALSE means the path is not a key of state.files.
NoTrack == [has |-> FALSE, rev |-> 0, hash |-> 0, deleted |-> FALSE, conflictOnly |-> FALSE]
EmptyState == [cursor |-> 0, files |-> [p \in Paths |-> NoTrack]]
NoReq   == [path |-> None, base |-> 0, hash |-> 0, blob |-> 0, deleted |-> FALSE, from |-> "push"]
NoPend  == [e |-> NoRow, path |-> None]

Max(a, b) == IF a > b THEN a ELSE b
Track(rev, hash, del) == [has |-> TRUE, rev |-> rev, hash |-> hash, deleted |-> del, conflictOnly |-> FALSE]
TrackConflict(rev, hash) == [has |-> TRUE, rev |-> rev, hash |-> hash, deleted |-> FALSE, conflictOnly |-> TRUE]

\* Ancestry of a version through user saves.
RECURSIVE AncOrSelf(_)
AncOrSelf(v) == IF v = 0 THEN {} ELSE {v} \cup AncOrSelf(parent[v])

StrictAnc(u, v) == u /= 0 /\ u /= v /\ u \in AncOrSelf(v)

\* Rows with rev > since, ORDER BY rev ASC (store.rs).
RECURSIVE SortByRev(_)
SortByRev(S) ==
    IF S = {} THEN << >>
    ELSE LET m == CHOOSE p \in S : \A q \in S : server[p].rev <= server[q].rev
         IN  << [path |-> m, rev |-> server[m].rev, hash |-> server[m].hash,
                 blob |-> server[m].blob, deleted |-> server[m].deleted,
                 dev |-> server[m].dev] >> \o SortByRev(S \ {m})

\* is_local_dirty (lib.rs). local = 0 is `local_hash == None`.
Dirty(local, t) ==
    CASE local /= 0 /\ t.has      -> local /= t.hash
      [] local /= 0 /\ ~t.has     -> TRUE
      [] local = 0  /\ t.has      -> ~t.deleted /\ ~t.conflictOnly
      [] OTHER                    -> FALSE

\* Does device d hold version v of path p (in the content it pushes, a
\* conflict copy, or a file its user deleted)?
Holds(d, p, v, pushed) ==
    \/ v \in AncOrSelf(pushed)
    \/ \E w \in ccopy[d][p] : v \in AncOrSelf(w)
    \/ \E x \in userDeleted : x[1] = d /\ x[2] = p /\ v \in AncOrSelf(x[3])

-----------------------------------------------------------------------------
Init ==
    /\ server = [p \in Paths |-> NoRow]
    /\ latestRev = 0
    /\ pgVaultLock = None
    /\ disk = [d \in Devices |-> [p \in Paths |-> 0]]
    /\ ccopy = [d \in Devices |-> [p \in Paths |-> {}]]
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
    /\ staleRollback = {}
    /\ wipedRemoteEdit = {}
    /\ nDeletes = 0
    /\ nCrashes = 0

ClientVars == <<mem, pullBuf, pullLatest, pending, scanSnap, pushQ, delQ, req>>
History    == <<nextV, parent, userDeleted, blind, staleRollback, wipedRemoteEdit, nDeletes, nCrashes>>

-----------------------------------------------------------------------------
(* User actions: the Mac app / CLI write_capture, or an editor save.        *)
UserCanAct(d) == EditsDuringSync \/ pc[d] = "idle"

UserSave(d, p) ==
    /\ nextV <= MaxVersions /\ UserCanAct(d)
    /\ disk' = [disk EXCEPT ![d][p] = nextV]
    /\ parent' = [parent EXCEPT ![nextV] = disk[d][p]]
    /\ nextV' = nextV + 1
    /\ UNCHANGED <<server, latestRev, pgVaultLock, ccopy, saved, pc, ClientVars,
                   userDeleted, blind, staleRollback, wipedRemoteEdit, nDeletes, nCrashes>>

UserDelete(d, p) ==
    /\ disk[d][p] /= 0 /\ nDeletes < MaxDeletes /\ UserCanAct(d)
    /\ disk' = [disk EXCEPT ![d][p] = 0]
    /\ userDeleted' = userDeleted \cup {<<d, p, disk[d][p]>>}
    /\ nDeletes' = nDeletes + 1
    /\ UNCHANGED <<server, latestRev, pgVaultLock, ccopy, saved, pc, ClientVars,
                   nextV, parent, blind, staleRollback, wipedRemoteEdit, nCrashes>>

-----------------------------------------------------------------------------
(* sync_once, one step per await-delimited block.                          *)

\* `let mut state = self.load_state();`
StartSync(d) ==
    /\ pc[d] = "idle"
    /\ mem' = [mem EXCEPT ![d] = saved[d]]
    /\ pc' = [pc EXCEPT ![d] = "pull"]
    /\ UNCHANGED <<server, latestRev, pgVaultLock, disk, ccopy, saved, pullBuf, pullLatest,
                   pending, scanSnap, pushQ, delQ, req, History>>

\* GET /v1/sync/changes?since_rev=last_synced_rev
\* SQLite runs in a read transaction; Postgres uses REPEATABLE READ READ ONLY.
Pull(d) ==
    /\ pc[d] = "pull"
    /\ pullBuf' = [pullBuf EXCEPT ![d] =
                     SortByRev({p \in Paths : server[p].rev > mem[d].cursor})]
    /\ pullLatest' = [pullLatest EXCEPT ![d] = latestRev]
    /\ pc' = [pc EXCEPT ![d] = "apply"]
    /\ UNCHANGED <<server, latestRev, pgVaultLock, disk, ccopy, saved, mem, pending,
                   scanSnap, pushQ, delQ, req, History>>

\* For each pulled entry: skip if already tracked at rev >= entry.rev, handle
\* deleted or already-identical without an await (checkpointing state, F6), else await download.
ApplyEntry(d) ==
    /\ pc[d] = "apply"
    /\ IF pullBuf[d] = << >>
       THEN /\ mem' = [mem EXCEPT ![d].cursor = Max(@, pullLatest[d])]
            /\ pc' = [pc EXCEPT ![d] = "scan"]
            /\ UNCHANGED <<disk, saved, pullBuf, pending>>
       ELSE LET e     == Head(pullBuf[d])
                p     == e.path
                local == disk[d][p]
                t     == mem[d].files[p]
                dirty == Dirty(local, t)
            IN
            IF t.has /\ t.rev >= e.rev THEN
                 \* Already applied or committed this revision (e.g. own push).
                 /\ mem' = [mem EXCEPT ![d].cursor = Max(@, e.rev)]
                 /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<disk, saved, pc, pending>>
            ELSE IF e.deleted THEN
                 /\ disk' = IF ~dirty /\ local /= 0
                            THEN [disk EXCEPT ![d][p] = 0] ELSE disk
                 /\ mem' = [mem EXCEPT ![d].files[p] = Track(e.rev, e.hash, TRUE),
                                       ![d].cursor = Max(@, e.rev)]
                 /\ saved' = [saved EXCEPT ![d] = mem'[d]]
                 /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<pc, pending>>
            ELSE IF local /= 0 /\ local = e.hash THEN
                 /\ mem' = [mem EXCEPT ![d].files[p] = Track(e.rev, e.hash, FALSE),
                                       ![d].cursor = Max(@, e.rev)]
                 /\ saved' = [saved EXCEPT ![d] = mem'[d]]
                 /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<disk, pc, pending>>
            ELSE
                 \* await download_and_decrypt; disk state is re-checked in ApplyWrite (F3).
                 /\ pending' = [pending EXCEPT ![d] = [e |-> e, path |-> p]]
                 /\ pc' = [pc EXCEPT ![d] = "applyWrite"]
                 /\ UNCHANGED <<disk, mem, saved, pullBuf>>
    /\ UNCHANGED <<server, latestRev, pgVaultLock, ccopy, pullLatest, scanSnap,
                   pushQ, delQ, req, History>>

\* After download_and_decrypt().await returns: re-read disk and recompute dirty (F3),
\* restore remote edit when local file was deleted (F7), write unique conflict copies when
\* local edit collides (F2) with conflictOnly = TRUE (F7), and checkpoint saved state (F6).
ApplyWrite(d) ==
    /\ pc[d] = "applyWrite"
    /\ LET e     == pending[d].e
           p     == pending[d].path
           local == disk[d][p]
           t     == mem[d].files[p]
           dirty == Dirty(local, t)
       IN /\ IF local /= 0 /\ local = e.hash THEN
                  /\ UNCHANGED <<disk, ccopy>>
             ELSE IF local /= 0 /\ dirty THEN
                  /\ ccopy' = [ccopy EXCEPT ![d][p] = @ \cup {e.blob}]
                  /\ UNCHANGED disk
             ELSE
                  /\ disk' = [disk EXCEPT ![d][p] = e.blob]
                  /\ UNCHANGED ccopy
          /\ mem' = [mem EXCEPT ![d].files[p] =
                                  IF local /= 0 /\ local /= e.hash /\ dirty
                                  THEN TrackConflict(e.rev, e.hash)
                                  ELSE Track(e.rev, e.hash, FALSE),
                                ![d].cursor = Max(@, e.rev)]
          /\ saved' = [saved EXCEPT ![d] = mem'[d]]
    /\ pullBuf' = [pullBuf EXCEPT ![d] = Tail(@)]
    /\ pending' = [pending EXCEPT ![d] = NoPend]
    /\ pc' = [pc EXCEPT ![d] = "apply"]
    /\ UNCHANGED <<server, latestRev, pgVaultLock, pullLatest, scanSnap, pushQ, delQ,
                   req, History>>

\* let disk_files = self.scan_syncable_files_cached(&state);
Scan(d) ==
    /\ pc[d] = "scan"
    /\ scanSnap' = [scanSnap EXCEPT ![d] = disk[d]]
    /\ pushQ' = [pushQ EXCEPT ![d] =
                   SelectSeq(PathOrder, LAMBDA p : disk[d][p] /= 0)]
    /\ pc' = [pc EXCEPT ![d] = "push"]
    /\ UNCHANGED <<server, latestRev, pgVaultLock, disk, ccopy, saved, mem, pullBuf,
                   pullLatest, pending, delQ, req, History>>

\* For each scanned file: skip if unchanged (and not conflictOnly), else fs::read,
\* compute plaintext_hash from the exact bytes read (F5), re-check unchanged, and upload.
PushNext(d) ==
    /\ pc[d] = "push"
    /\ IF pushQ[d] = << >>
       THEN /\ delQ' = [delQ EXCEPT ![d] =
                          SelectSeq(PathOrder, LAMBDA p : mem[d].files[p].has)]
            /\ pc' = [pc EXCEPT ![d] = "del"]
            /\ UNCHANGED <<pushQ, req>>
       ELSE LET p   == Head(pushQ[d])
                t   == mem[d].files[p]
                h   == scanSnap[d][p]
                cur == disk[d][p]
                unchanged(v) == t.has /\ ~t.deleted /\ ~t.conflictOnly /\ t.hash = v
            IN
            IF unchanged(h) \/ cur = 0 \/ unchanged(cur) THEN
                 /\ pushQ' = [pushQ EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<pc, req, delQ>>
            ELSE
                 /\ req' = [req EXCEPT ![d] =
                              [path |-> p, base |-> IF t.has THEN t.rev ELSE 0,
                               hash |-> cur, blob |-> cur, deleted |-> FALSE,
                               from |-> "push"]]
                 /\ pushQ' = [pushQ EXCEPT ![d] = Tail(@)]
                 /\ pc' = [pc EXCEPT ![d] = "commit"]
                 /\ UNCHANGED delQ
    /\ UNCHANGED <<server, latestRev, pgVaultLock, disk, ccopy, saved, mem, pullBuf, pullLatest,
                   pending, scanSnap, History>>

\* For each tracked live (not deleted, not conflictOnly) path absent on disk, POST delete commit.
DelNext(d) ==
    /\ pc[d] = "del"
    /\ IF delQ[d] = << >>
       THEN /\ pc' = [pc EXCEPT ![d] = "save"]
            /\ UNCHANGED <<delQ, req>>
       ELSE LET p == Head(delQ[d])
                t == mem[d].files[p]
            IN
            IF ~t.has \/ t.deleted \/ t.conflictOnly \/ scanSnap[d][p] /= 0 \/ disk[d][p] /= 0 THEN
                 /\ delQ' = [delQ EXCEPT ![d] = Tail(@)]
                 /\ UNCHANGED <<pc, req>>
            ELSE
                 /\ req' = [req EXCEPT ![d] =
                              [path |-> p, base |-> t.rev, hash |-> 0, blob |-> 0,
                               deleted |-> TRUE, from |-> "del"]]
                 /\ delQ' = [delQ EXCEPT ![d] = Tail(@)]
                 /\ pc' = [pc EXCEPT ![d] = "commit"]
    /\ UNCHANGED <<server, latestRev, pgVaultLock, disk, ccopy, saved, mem, pullBuf,
                   pullLatest, pending, scanSnap, pushQ, History>>

\* store.rs conflict test.
IsConflict(row, r) == row.rev /= 0 /\ row.rev /= r.base /\ row.hash /= r.hash

\* latest_rev + 1, upsert row, Committed.
\* Client updates & checkpoints state.files[p] WITHOUT advancing last_synced_rev (F1, F6).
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
       /\ staleRollback' =
            IF row.rev /= 0 /\ ~row.deleted /\ ~r.deleted /\ StrictAnc(r.blob, row.blob)
            THEN staleRollback \cup {<<d, p, row.blob, r.blob>>} ELSE staleRollback
       /\ wipedRemoteEdit' =
            IF row.rev /= 0 /\ ~row.deleted /\ r.deleted
               /\ ~(\E x \in userDeleted : x[1] = d /\ x[2] = p /\ row.blob \in AncOrSelf(x[3]))
            THEN wipedRemoteEdit \cup {<<d, p, row.blob>>} ELSE wipedRemoteEdit
       /\ mem' = [mem EXCEPT ![d].files[p] = Track(new, r.hash, r.deleted)]
       /\ saved' = [saved EXCEPT ![d].files[p] = Track(new, r.hash, r.deleted)]
       /\ pc' = [pc EXCEPT ![d] = r.from]

\* Client handling of PushCommitResponse::Conflict (without advancing cursor, F1;
\* unique conflict copy, F2; conflictOnly = TRUE for live remote conflict, F7; checkpoint, F6).
OnConflict(d, row) ==
    LET r == req[d]
        p == r.path
    IN IF r.from = "del" THEN
            /\ pc' = [pc EXCEPT ![d] = "del"]
            /\ UNCHANGED <<ccopy, mem, saved>>
       ELSE IF row.deleted THEN
            /\ mem' = [mem EXCEPT ![d].files[p] = Track(row.rev, row.hash, TRUE)]
            /\ saved' = [saved EXCEPT ![d].files[p] = Track(row.rev, row.hash, TRUE)]
            /\ pc' = [pc EXCEPT ![d] = "push"]
            /\ UNCHANGED ccopy
       ELSE
            /\ ccopy' = [ccopy EXCEPT ![d][p] = @ \cup {row.blob}]
            /\ mem' = [mem EXCEPT ![d].files[p] = TrackConflict(row.rev, row.hash)]
            /\ saved' = [saved EXCEPT ![d].files[p] = TrackConflict(row.rev, row.hash)]
            /\ pc' = [pc EXCEPT ![d] = "push"]

\* SQLite: whole commit_entry runs under self.conn.lock() in IMMEDIATE transaction.
CommitSqlite(d) ==
    /\ Backend = "sqlite" /\ pc[d] = "commit"
    /\ LET row == server[req[d].path] IN
       IF IsConflict(row, req[d])
       THEN /\ OnConflict(d, row)
            /\ UNCHANGED <<server, latestRev, blind, staleRollback, wipedRemoteEdit>>
       ELSE /\ WriteRow(d)
            /\ UNCHANGED ccopy
    /\ UNCHANGED <<pgVaultLock, disk, pullBuf, pullLatest, pending, scanSnap, pushQ,
                   delQ, req, nextV, parent, userDeleted, nDeletes, nCrashes>>

\* Postgres step 1: `SELECT latest_rev FROM vaults WHERE vault_id = $1 FOR UPDATE` (F4).
PgCheck(d) ==
    /\ Backend = "postgres" /\ pc[d] = "commit"
    /\ pgVaultLock \in {None, d}
    /\ LET p   == req[d].path
           row == server[p]
       IN IF IsConflict(row, req[d])
          THEN /\ OnConflict(d, row)
               /\ UNCHANGED pgVaultLock
          ELSE /\ pgVaultLock' = d
               /\ pc' = [pc EXCEPT ![d] = "pgWrite"]
               /\ UNCHANGED <<ccopy, mem, saved>>
    /\ UNCHANGED <<server, latestRev, disk, pullBuf, pullLatest, pending, scanSnap,
                   pushQ, delQ, req, History>>

\* Postgres step 2: UPDATE vaults ... RETURNING latest_rev, upsert entry, commit & release lock.
PgWrite(d) ==
    /\ Backend = "postgres" /\ pc[d] = "pgWrite"
    /\ WriteRow(d)
    /\ pgVaultLock' = None
    /\ UNCHANGED <<disk, ccopy, pullBuf, pullLatest, pending, scanSnap, pushQ,
                   delQ, req, nextV, parent, userDeleted, nDeletes, nCrashes>>

\* save_state(&state) atomically.
Save(d) ==
    /\ pc[d] = "save"
    /\ saved' = [saved EXCEPT ![d] = mem[d]]
    /\ pc' = [pc EXCEPT ![d] = "idle"]
    /\ UNCHANGED <<server, latestRev, pgVaultLock, disk, ccopy, mem, pullBuf, pullLatest,
                   pending, scanSnap, pushQ, delQ, req, History>>

\* Crash or network error mid sync_once. An open Postgres tx rolls back & releases pgVaultLock.
Crash(d) ==
    /\ pc[d] /= "idle" /\ nCrashes < MaxCrashes
    /\ pc' = [pc EXCEPT ![d] = "idle"]
    /\ pgVaultLock' = IF pgVaultLock = d THEN None ELSE pgVaultLock
    /\ nCrashes' = nCrashes + 1
    /\ UNCHANGED <<server, latestRev, disk, ccopy, saved, ClientVars,
                   nextV, parent, userDeleted, blind, staleRollback, wipedRemoteEdit, nDeletes>>

Next ==
    \E d \in Devices :
        \/ \E p \in Paths : UserSave(d, p) \/ UserDelete(d, p)
        \/ StartSync(d) \/ Pull(d) \/ ApplyEntry(d) \/ ApplyWrite(d) \/ Scan(d)
        \/ PushNext(d) \/ DelNext(d) \/ CommitSqlite(d) \/ PgCheck(d) \/ PgWrite(d)
        \/ Save(d) \/ Crash(d)

Spec == Init /\ [][Next]_vars

StateBound == latestRev <= MaxRev

Live(d) == IF pc[d] = "idle" THEN << >>
           ELSE <<mem[d], pullBuf[d], pullLatest[d], pending[d], scanSnap[d],
                  pushQ[d], delQ[d], req[d]>>
View == <<server, latestRev, pgVaultLock, disk, ccopy, saved, pc, [d \in Devices |-> Live(d)],
          nextV, parent, userDeleted, blind, staleRollback, wipedRemoteEdit, nDeletes, nCrashes>>

-----------------------------------------------------------------------------
(* Properties                                                              *)

TypeOK ==
    /\ latestRev \in Nat
    /\ \A p \in Paths : server[p].rev \in 0..latestRev
    /\ \A d \in Devices : pc[d] \in {"idle", "pull", "apply", "applyWrite", "scan",
                                     "push", "del", "commit", "pgWrite", "save"}

RevsUnique ==
    \A p, q \in Paths : p /= q /\ server[p].rev /= 0 => server[p].rev /= server[q].rev

RevsMonotonic ==
    [][ /\ latestRev' >= latestRev
        /\ \A p \in Paths : server'[p] /= server[p] =>
              /\ server'[p].rev > server[p].rev
              /\ server'[p].rev = latestRev' ]_vars

NoBlindOverwrite == blind = {}

\* F6: Once server[p] holds version v, it NEVER later replaces v with a strict ancestor of v.
NoStaleRollback == staleRollback = {}

\* F7: A local delete NEVER pushes a tombstone wiping another device's newer edit.
NoRemoteEditWipedByLocalDelete == wipedRemoteEdit = {}

NoSkippedRevision ==
    \A d \in Devices, p \in Paths :
        (server[p].rev /= 0 /\ server[p].rev <= saved[d].cursor)
            => (saved[d].files[p].has /\ saved[d].files[p].rev >= server[p].rev)

Kept ==
    ({disk[d][p] : d \in Devices, p \in Paths}
     \cup UNION {ccopy[d][p] : d \in Devices, p \in Paths}
     \cup {server[p].blob : p \in {q \in Paths : ~server[q].deleted}}
     \cup {x[3] : x \in userDeleted}) \ {0}

NoSilentLoss ==
    \A v \in 1..(nextV - 1) : \E x \in Kept : v \in AncOrSelf(x)
=============================================================================

# Source stores: where document bytes live, and how to run each backend

Every ingested document has exactly one home for its raw bytes, selected by
`MUNARIUM_SOURCE_STORE`. This guide is the operational companion to
[loading-corpora.md](loading-corpora.md) (which explains what a "source" *is*
and the filename-is-identity rule): how each backend authenticates, how to
stand one up locally, and what fails closed when you misconfigure it.

## Why an object store, and what changed

Postgres `BYTEA` was never going to carry the 580 MB insurance corpus or the
514 MB LOC harvest — documents belong in object storage, with Postgres holding
the metadata row. The seam is the `SourceStore` trait in `munarium-core`; behind
it, one adapter (`munarium-store-objects`, built on Apache Arrow's
[`object_store`](https://docs.rs/object_store) crate, v0.14) serves Azure
Blob, S3, GCS, and the local filesystem. It **replaced** the hand-rolled
`munarium-store-az` crate — with a test pinning that Azure recorded URIs stayed
byte-identical across the swap, so no existing row changed meaning. The
in-memory backend stays `munarium-store-mem`; the Postgres fallback lives in the
pg retrieval crate (`source_blobs` table).

Whatever the backend, every source row records `storage_backend` and a
**credential-free** `blob_uri` (also test-enforced — a SAS token can never
leak into a recorded URI), so `GET /v1/sources/{id}` always tells you where
the bytes went without telling anyone how to get in.

## The backend matrix

| Backend | When | Env vars | Credential |
|---|---|---|---|
| `az` | deployed default (pg store) | `MUNARIUM_AZURE_STORAGE_ACCOUNT` (**required**, fails closed), `MUNARIUM_AZURE_BLOB_CONTAINER` (default `sources`), `MUNARIUM_BLOB_AUTH` (`managed_identity` default \| `sas`), `MUNARIUM_AZURE_CLIENT_ID` (user-assigned identity; unset = system-assigned), `MUNARIUM_BLOB_SAS_REF` (required under `sas`), `MUNARIUM_AZURE_BLOB_ENDPOINT` (Azurite/sovereign override) | managed identity — no secret exists |
| `s3` | AWS, or any S3-compatible (MinIO, R2) | `MUNARIUM_S3_BUCKET` (**required**, fails closed), `MUNARIUM_S3_REGION`, `MUNARIUM_S3_ENDPOINT`, `MUNARIUM_S3_FORCE_PATH_STYLE` (default `true` iff endpoint set), `MUNARIUM_S3_ACCESS_KEY_ID` + `MUNARIUM_S3_SECRET_KEY_REF` (static pair, both-or-neither) | ambient AWS chain, or the static pair |
| `gcs` | Google Cloud Storage | `MUNARIUM_GCS_BUCKET` (**required**, fails closed), `MUNARIUM_GCS_CREDENTIALS_REF` (env-var name or `file:/path` yielding key JSON) | `GOOGLE_APPLICATION_CREDENTIALS` / metadata server, or the ref |
| `file` | single-node, air-gapped, tests | `MUNARIUM_FILE_ROOT` (**required** — no silent temp-dir default; created if absent) | filesystem permissions |
| `pg` | offline/CI fallback (the dev compose profile) | none beyond `MUNARIUM_DATABASE_URL` | the database credential |
| `mem` | in-process tests (memory store default) | none | none |

The env-var semantics above are copied from the
[README env table](../../README.md#configuration-env-vars) — that table is the
contract; this one is the tour.

## Local dev with MinIO, end to end

The compose file ships an S3-compatible target behind a profile, so the normal
dev loop and CI never start it:

```powershell
cd server
docker compose --profile s3 up -d minio

# Create the bucket once (mc ships inside the MinIO image):
docker compose exec minio mc alias set local http://127.0.0.1:9000 minioadmin minioadmin
docker compose exec minio mc mb --ignore-existing local/sources
```

Run the server against it — static credentials, with the secret as a **ref**
(an env-var *name*), never inline:

```powershell
$env:MUNARIUM_SOURCE_STORE = 's3'
$env:MUNARIUM_S3_BUCKET = 'sources'
$env:MUNARIUM_S3_ENDPOINT = 'http://127.0.0.1:9000'   # http allowed for loopback tooling
$env:MUNARIUM_S3_ACCESS_KEY_ID = 'minioadmin'
$env:MINIO_SECRET = 'minioadmin'
$env:MUNARIUM_S3_SECRET_KEY_REF = 'MINIO_SECRET'      # the NAME of the var, not the value
cargo run -p munarium-server
```

Path-style addressing defaults on when an endpoint is set (MinIO needs it;
AWS prefers virtual-hosted), so there is nothing else to flip.

The gated integration test proves the round trip — put/exists/get/delete plus
the credential-free-URI assertion — and skips vacuously when the endpoint var
is unset, the same contract as the pg-gated tests:

```powershell
$env:MUNARIUM_TEST_S3_ENDPOINT = 'http://127.0.0.1:9000'
cargo test -p munarium-store-objects --test s3_integration
```

## S3, GCS, and file in production

**The posture is ambient-first.** On AWS, leave the static pair unset and the
adapter uses the standard chain — env vars, web identity/IRSA on EKS, the
instance profile on EC2. On GCP, `GOOGLE_APPLICATION_CREDENTIALS` or the
metadata server. The static escape hatches exist for off-cloud tooling
(`MUNARIUM_S3_ACCESS_KEY_ID` + `MUNARIUM_S3_SECRET_KEY_REF`;
`MUNARIUM_GCS_CREDENTIALS_REF`) and every secret goes through the same ref seam
the BYOK provider keys use: an env-var name, or `file:/path` for a mounted
secret — never the material in configuration.

**Everything fails closed.** No backend has a guessable default: `s3` without
a bucket, `gcs` without a bucket, `file` without a root, and `az` without an
account all refuse to start rather than invent a location. Half a static S3
credential — a key id without `MUNARIUM_S3_SECRET_KEY_REF`, or the reverse — is
refused too, because a half-configured credential is a misconfiguration, not
a fallback to ambient.

The file backend writes `MUNARIUM_FILE_ROOT/{tenant}/{logical path}`.
Use file storage for small installations with few Servers. On every
heartbeat each Server reads every other file Server's marker. For larger
installations use an object store or PostgreSQL.

Use private storage only with a single Server. Multiple Servers sharing a
PostgreSQL catalog must see the same files, even when each declares one
replica. Each creates a fresh `.munarium-root-*` marker outside the tenant
directories, reads the other markers on each heartbeat and reports which
set it could read. Clean shutdown removes the marker. A marker left by a
crash grants no authority after the corresponding heartbeat expires.

A missing marker can indicate a delayed network mount. A new Server waits
for its first check before becoming ready. If it cannot see an earlier
Server's marker, it stays unready. Once ready, it allows about 30 seconds
for a missing marker to reappear. The database orders starts by its own
clock, breaking ties by replica ID. Only the later Server loses readiness.
The earlier Server can have the wrong directory. It logs both instances
if it cannot see the later marker. Either discrepancy blocks a move or
retirement. Restore the shared mount and allow the heartbeats to converge.
Do not copy marker files between private directories. The check runs at
startup and continues while the process is unready. See the
[upgrade guide](server-1.7.md#shared-file-storage) for mixed versions.

### Parts of unfinished uploads

Server sends an evidence artifact above 8 MiB to an object store in parts.
On S3 and GCS, it removes them when an upload fails or the client disconnects.
After a crash, or when the store cannot be reached, parts can remain. No read
returns them and a listing of objects does not show them, but S3 and GCS
charge for them.

- **S3:** add a lifecycle rule with `AbortIncompleteMultipartUpload` after one
  day. Server's identity needs `s3:AbortMultipartUpload` beside `s3:PutObject`.
- **GCS:** add a lifecycle rule with the action `AbortIncompleteMultipartUpload`.
  A role of your own needs `storage.multipartUploads.create` and
  `storage.multipartUploads.abort`. The role Storage Object User has both.
- **Azure Blob:** no rule is needed. Server cannot remove the parts of an upload
  that failed, and Azure removes them after a week.

Without the permission to remove parts, uploads still work and the rule cleans up.

## Azure specifics

- **Managed identity is the default and there is no storage secret.** The
  example AKS module creates its storage account with
  `shared_access_key_enabled = false`, so a key cannot leak because none
  exists; do the same. The adapter builds its Azure client with
  `from_env()` deliberately: on Container Apps / App Service the credential
  endpoint is `IDENTITY_ENDPOINT` + `IDENTITY_HEADER` (read per request —
  the header rotates), which `from_env()` picks up and a plain builder does
  not; VMs and AKS nodes without those variables fall back to classic IMDS.
- **SAS-by-ref** (`MUNARIUM_BLOB_AUTH=sas` + `MUNARIUM_BLOB_SAS_REF`) exists for
  off-Azure tooling that must reach blob; point it at a separate, CI-facing
  account rather than the production one. The SAS never appears in recorded
  URIs.
- **Azurite** and sovereign clouds: `MUNARIUM_AZURE_BLOB_ENDPOINT` overrides the
  endpoint; everything else is unchanged.
- **Operators checking blobs need data-plane RBAC of their own.** Verifying
  that a document landed at its logical path
  (`az storage blob exists --auth-mode login`) runs as *the operator*, and
  control-plane Owner/Contributor does not grant blob reads. Storage Blob
  Data **Reader** on the source account is the minimum.

## Rehearse a copy to object storage

Use `munarium-server originals copy` and `originals verify` **only on an isolated database copy and
exclusive test stores**. Restore the source files with the catalog if you
use a file store. Apply migrations through 0166 to that copy first. Use
data authorized for the rehearsal. Never attach the rehearsal target to
a serving installation. An upgrade starts no copy.

Stop all processes that can reach the copies. The command rejects live
or unconfirmed Server heartbeats in any environment, takes a transaction
lock to exclude a second copier and holds shared table locks against
catalog changes. A process without a heartbeat or one writing files
directly cannot be detected reliably. The operator confirms isolation
with `--isolated yes`. The command starts no listener or background sweep.

Set `MUNARIUM_STORE=postgres` and point `MUNARIUM_DATABASE_URL` at the
isolated copy. Set `MUNARIUM_SOURCE_STORE=pg` or use `file` with an
existing `MUNARIUM_FILE_ROOT`. Evidence has no per-row backend. It must
reside in the selected source store. Use a new empty bucket or container
and grant exclusive access for the entire rehearsal, including retries.
The command lists and reads it, creates an identifying marker and may
write or replace tenant objects. It never deletes objects.

Set `MUNARIUM_MOVE_BUCKET` and choose the destination with
`MUNARIUM_MOVE_STORE`. The following option names share the
`MUNARIUM_MOVE_` prefix. Set these in the command environment only.
Use secret references for credentials. The client libraries also read
ambient cloud settings and identities in that process.

| Store | Destination settings |
|---|---|
| `s3` | Set `REGION`. Supply `ENDPOINT` for a custom path-style service. Supply `ACCESS_KEY_ID` and `SECRET_KEY_REF` together or use the ambient chain. |
| `az` | Set `ACCOUNT`. Supply `ENDPOINT` for a custom service. Use managed identity with optional `CLIENT_ID`, or set `SAS_REF`. |
| `gcs` | Use ambient Google credentials or set `CREDENTIALS_REF`. |

Use one fresh UUID for the move. For example, with two transfers,
a 512 MiB payload budget and 50 MiB/s of logical input, run

```sh
munarium-server originals copy --isolated yes --move "$move_id" \
  --parallelism 2 --memory-bytes 536870912 --bytes-per-second 52428800
munarium-server originals verify --isolated yes --move "$move_id" \
  --parallelism 2 --memory-bytes 536870912 --bytes-per-second 52428800
```

The budget reserves two copies of each payload. Allow extra memory for
runtime and transport buffers. The command spaces object starts by
declared length. A single transfer can burst above that rate. Use the
same ID and stores to resume. It reads both sides, checks byte counts
and SHA-256 against the catalog, and skips matching bytes. Verification
updates the catalog receipts without writing destination objects.
It also lists the target to find unexpected keys. Each pass starts
a fresh comparison. A failed process leaves its obligations in place.

Check the exit status and final counts. A nonzero exit requires
investigation. Denied originals remain at their old location. Retained
held bytes must match. Pending uploads with bytes are included. An
unspent grant without bytes is counted as unstaged. A spent grant
without bytes, any unexpected object, inconsistent revision, backend
mismatch or pending purge blocks verification. Reported errors omit
filenames and contents. An open denial blocks verification even if its
source row is gone. So does any expired, unpurged evidence without a legal
hold, including a pending upload. Budget two PostgreSQL connections beyond
`--parallelism` for the catalog lock and page reader.

Even successful verification **does not authorize removal of the
old store**. Before writing, the command records both locations in
`original_move_locations`. Denial remains effective and legal holds
still apply. Cleanup stays pending while a location is outstanding,
including after an interrupted write. Keep the catalog and both stores
until an authorized cleanup accounts for every location. This command
offers no retirement or live switch. In particular, never change a
cloud account or endpoint under a cloud index artifact store. That
client reuses the source account. The rehearsal leaves the index
configuration unchanged.

## Pausing original and evidence writes

Migration 0163 leaves writes open. To drain a live PostgreSQL catalog,
upgrade every Server and stop all older and external writers. Prevent
their restart and revoke their write access before confirming the fence.
A heartbeat alone cannot rule out a disconnected writer. The pause command
also refuses older replicas until their heartbeats have expired and the
ten-minute uncertainty interval has passed. Older replicas cannot register
while paused.

With the serving database settings, use a fresh UUID for each pause.

```sh
munarium-server originals pause --move "$move_id" --older-writers-fenced yes
munarium-server originals status
munarium-server originals resume --move "$move_id"
```

Poll status until it reports `paused` with zero writers. Exit 3 means
the pause is active and writers are draining. Check the move ID before
resuming. Each admitted operation renews a 60-second lease every 15
seconds. A lost lease prevents publication. Transaction pooling works
because leases are database rows. Wait for outstanding provider operations
from a failed process to settle before relying on a drain. The cleanup
sweep removes expired leases even if nobody requests a pause.

Migration 0165 adds write tracking for moves. It leaves tracking off at
upgrade. During tracking, each writer records the tenant and path before
writing bytes. This invalidates a verification receipt at that path. The
same happens when the lease ends, so a copy that raced the writer needs
a new check. Let writers admitted before tracking began drain before
trusting any receipts.

New uploads and evidence purges return 503 with `Retry-After: 5`.
Byte cleanup waits. Denials, holds, reads and unrelated writes continue.
A pause survives restarts. It neither authorizes live copying nor switches
stores. Keep the old store through the recovery window and while any open
denial or location obligation remains.

## Move originals while serving reads

Apply migration 0166 and upgrade all Servers. No move starts on upgrade.
Fence older binaries and every other process that can change either
store. Keep both stores exclusive to this catalog. A heartbeat cannot
detect an old process that can still write files after losing contact.
Confirm stopped instances, wait for storage requests from failed
processes to settle and keep the old bytes through the deployer's recovery
window. Do not point the Server at the destination until preparation
succeeds. Use a new UUID for each move.

Keep the command's database and source settings fixed throughout,
even while restarting Servers with new settings. Set the destination
with the separate `MUNARIUM_MOVE_*` options above. For a fresh, empty
file directory use `MUNARIUM_MOVE_STORE=file` and add
`--target-root PATH`. For the same catalog's PostgreSQL blob table
use `MUNARIUM_MOVE_STORE=pg`. File Servers must see each other's
markers and the command must see them too. Use the same absolute
directory name on all machines. A cloud index shares the original
store's client settings. Move that index to independent storage first.
This release blocks live moves while a Server reports a cloud index.

A restored catalog still checks the recorded store identity. Preserve
the store address and move marker or follow
[Restoring to another store](#restoring-to-another-store).

The following example allows two concurrent objects, a 512 MiB
payload budget and 50 MiB per second. Replace the example seven-day
recovery period with at least your deployment's recovery window.

```sh
set -- --move "$move_id" --older-writers-fenced yes --recovery-seconds 604800 \
  --parallelism 2 --memory-bytes 536870912 --bytes-per-second 52428800
munarium-server originals live copy "$@"
munarium-server originals pause --move "$move_id" --older-writers-fenced yes
munarium-server originals status
munarium-server originals live prepare "$@"
```

Run each command separately and check its result. Repeat `live copy`
as needed before pausing. A command lease expires after 60 seconds.
Tracking and the pause survive a crash. Keep the same move ID, stores
and recovery period when retrying. The command records cleanup for
both locations before copying. It checks length and SHA-256 on both
sides, reuses receipts for unchanged revisions and reads staged uploads
again. Remaining counts are estimates during writes. Allow for pending
uploads, which are checked again even if they have no bytes yet.

Wait for zero writers before `live prepare`. The last comparison checks
the fleet and mount again and compares the target listing against
the receipts. Missing proofs and unexplained keys block the switch.
A denial keeps the original at its old location. A denied original on
hold may be the only copy. Release the hold if authorized or keep the
old store. The status report separates denied originals, denied originals
on hold, expired copies, holds and open purge requests.

Set the same `MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS` on the command and
Servers. With cleanup enabled the command runs due evidence cleanup
before the first copy. Held artifacts and those with outstanding location
obligations remain. With cleanup disabled the command copies and counts
expired artifacts because expiry alone leaves them readable. Purged
artifacts are always skipped.

If DELETE was requested after an interrupted copy, preparation reports
the tenant and evidence ID. It removes only an unfinished target created
by this move, checks that the target path is empty and releases the two
provisional records. Existing PostgreSQL rows are protected. Once the
command reports `destination clear`, run `originals live reopen` with the
same flags. This opens the original store for writes while tracking stays
on. Repeat the authorized DELETE or run ordinary expiry cleanup. Pause,
drain and prepare again. If the request applies to an already verified
copy, it stays pending until the inactive copy is retired.

A changed or missing revision requires investigation. Keep the
pause in place while resolving it. At an assumed 2,000 entries per
second for the comparison, a million entries take 8 minutes 20 seconds.
Three one-minute restarts bring this to 11 minutes 20 seconds, plus
drain time, the final transfers and the time for `finish` to update
source metadata in pages of 256. Measure that update separately on
the deployment's database. A return to PostgreSQL additionally
reads all existing destination bytes to count conflicting paths before
copying. Budget that time separately.

After preparation, restart Servers one at a time on the destination.
Each Server reads its own store. A denied request or mismatched digest
never causes a retry on the other store. Once all Servers report the
destination, run `munarium-server originals live finish "$@"`. This
updates source locations and reopens writes. Before writes resume you
can instead restart all Servers on the original store and run
`munarium-server originals live rollback "$@"`. The ordinary
`originals resume` command refuses an active move.

**After writes resume, reversal is a new move.** Changed PostgreSQL
paths block reversal to PostgreSQL until the old rows are retired.
Only missing or byte-identical rows are eligible. Use a fresh file
root or object container for conflicting paths. Neither switching nor
rolling back removes any byte or cancels a cleanup obligation.

Check `originals status` for each `repeat_delete` record. A manual
evidence DELETE refused with `evidence-delete-retry` leaves the bytes
in place. Repeat that authorized request after retiring the old copies.
The gauge `munarium_evidence_delete_retries` counts outstanding retries.

## Retiring copies after a live move

Use `originals status` first. The report lists each denied source with
an outstanding location. It counts pending PostgreSQL erasures and
denials without a PostgreSQL erasure request separately. A denied
source on hold can be the only copy. Release the hold if authorized
or keep the old store.

Keep Server's source settings pointed at the active store. Set
`MUNARIUM_MOVE_STORE` and its destination settings to identify the
inactive store. Use `--target-root PATH` only for a file root.
`--location source` selects the original side of this move and
`--location target` the destination, including after rollback.
For example, to inspect a list of inactive PostgreSQL copies, run

```sh
MUNARIUM_MOVE_STORE=pg munarium-server originals retire \
  --move "$move" --location source --declared-by "$operator" --list removals.tsv
```

Each line has a tenant, `source` or `evidence`, and an object ID,
separated by tabs. A list permits early retirement only for authorized
erasure of denied originals, expired committed evidence or an
artifact with a refused authorized DELETE. A request from the expiry
sweep alone never authorizes removal. A new hold blocks the action
even after the DELETE. A denied
external original requires the storage owner's removal procedure.
Use `--all yes` in place of the list for retirement of the whole
inactive store after the recovery window. Set MUNARIUM_RECOVERY_WINDOW_DAYS
to a positive whole number of days. Without it the command refuses
whole-store retirement. The longer of the current window and the move's
recovery interval applies. Time starts when the database first observes
the committed switch or rollback. After a crash that can be the first
retirement check. Resolve denials separately.
The command refuses an active store, an open move, an unresolved
hold, shared ownership of a denied source or a change that prevents identification.
A purge request by itself grants no permission.

Review the per-object results. A hold or a refusal leaves that object
open while eligible entries proceed. If PostgreSQL reports unexpected
rows, keep the store, reconcile the affected move IDs and path revisions
against the catalog and backups, and repeat the command. Never clear
a conflicting row by hand. Keep other writers out of the inactive
store. For files and cloud storage, the deployer removes the eligible
copies, including partial uploads and versions. Leave the empty file
root mounted for verification. For a whole store remove its marker
too. If a denial interrupted publication, remove the denied bytes
from any external store that could have received them, including
the serving store. The command checks that the current object is
absent. The cloud client cannot list earlier versions or unfinished
uploads. Only after checking and removing them at the provider may
the deployer supply `--versions-and-parts-removed yes`. The report
says “current object absent, older versions not checked” and records
the declaration.

Repeat with `--confirm yes` to record the result. For PostgreSQL this
command removes the matching inactive bytes itself. For an unreachable
store `--declare-unreachable yes` records “declared, not verified”
(declared by the operator, not verified). It cannot establish absence
for a denied original. If an inactive store is permanently lost, the
deployer can instead attest to its loss with `--declare-lost yes`.
The record distinguishes that declaration from verified removal.
The stated operator name is a declaration.
Each record has a timestamp. The command processes up to 128 entries
per page and reports each refusal. A retry of the whole store skips
closed entries. For lists, resubmit only unresolved entries.
Ordinary cleanup handles the live copy after the last inactive
obligation closes. A refused DELETE inside the retention period still
requires another authorized request.

## Restoring to another store

After a live move or rollback the catalog remembers the store address.
For an unchanged address keep the original marker and skip the rebind.
To change a file root, region, account, endpoint, bucket or container,
restore to an isolated store of the same backend type. For PostgreSQL
the identity travels with the database. Use a live move to change types.

1. Stop and fence every Server and operator job, including older versions.
   Restore the catalog. Follow the [recovery epoch procedure](../ops/backup-restore.md)
   through `munarium-server recovery-epoch advance "$LAST_WITNESS"` and
   set the new witness on each replica. Keep Servers stopped until the
   address is checked. Confirm stopped replicas and resolve any incomplete
   move before changing the address.
2. Restore the originals and evidence, including staged uploads and the
   exact `munarium-original-move` marker if present. Keep both stores
   isolated from writes. Configure the normal source settings for the
   restored store. Use a fresh UUID for `restore_id`.
3. Choose a positive number of parallel reads for the store. Use the
   following sequence with a fresh report directory. Wait for zero writers.
   The restore processes holds first and then checks declarations of
   missing bytes. Omit either file option when that list is empty.

   ```sh
   munarium-server originals pause --move "$restore_id" --older-writers-fenced yes
   munarium-server originals status
   munarium-server originals restore --move "$restore_id" --parallelism 16 \
     --declared-by "$operator" --holds holds.tsv --exceptions missing.tsv
   munarium-server object-check --mode presence --report "$report_directory"
   ```

4. Check the report for originals, sealed evidence and search artifacts.
   Investigate any unexpected loss or object that could not be checked.
   Configure every replica with the verified address. Keep traffic isolated.
   Resume with `munarium-server originals resume --move "$restore_id"`.
   Start one isolated Server and replay the rest of the exported journal,
   including denials. Only then admit users and start the other replicas.

Supply UTF-8 files with tab-separated fields, one object per line without
a header. The holds file takes tenant, `source` or `evidence`, and ID.
Include any holds placed since the backup. The exceptions file takes the
same three fields plus a reason. Use `erased` only for lawful removal after
the backup. It records a permanent source denial or an authorized evidence
deletion for ordinary cleanup. A hold prevents this. Use `lost` for
irrecoverable loss, even on hold. The record remains in the catalog.
Reads report the loss and `originals status` counts unresolved losses.
A new upload to that source path, a denial without a hold, completed evidence
purge or a later verified restore settles the loss. Its former location
stays recorded for cleanup. Both lists
record the stated operator name and database time. A declaration of loss
or erasure fails if bytes are present. No list deletes bytes.

Review each reported missing object before using its ID in a declaration.
Unheld committed evidence past expiry can be absent. The report counts
these objects. Enable periodic cleanup or repeat the authorized DELETE
to finish removal. A build that needs a lost original stops. A missing denied original
is reported and stays denied. On hold it requires a recorded copy elsewhere
or an explicit loss declaration. An unused grant may have no staged upload.

The restore command checks the marker, listing, lengths and SHA-256
digests. It reports missing, different and unexpected objects. It deletes
nothing. A failed comparison leaves the recorded address unchanged.
Correct the listed objects and repeat the command with the same pause ID.
If the process stops, registration stays blocked. Repeat the command to
take over the fence. Once metadata updates have begun, finish with the
same destination. Registration reopens after the new address and database
time are recorded together.

Earlier copies retain their cleanup obligations. Every restored object
adds both the former and restored locations under the restore ID. Permanent
loss closes nothing by itself. Use the explicit loss declaration at
retirement. To return to the first region, restore its bytes and marker
and repeat the full comparison under a fresh pause. If its outstanding
copies belong to a different set of objects, retire them first or use
a fresh container.

If whole-store retirement cannot read a directory such as `lost+found`,
the final check names it. Grant the verification account read and traversal
access there and repeat the check. Closed entries stay closed.

### Recovering an interrupted move or restore

Use `--abandon` only while writes have never resumed on the target.
The command refuses phase `active`. That store may have the only copy
of later uploads. Restore the current store or make a new live move.

First isolate every Server, advance the recovery epoch after restoring
a catalog and stop all jobs as above. For a replica that stopped without
signing off, confirm its shutdown before running
`munarium-server replicas confirm-stopped "$replica_id" --actor "$operator"`. Wait for any
copy lease to expire. Set the normal source settings to the intact
source or its restored copy of the same backend type. Include its marker.
Keep it isolated throughout the comparison.

**Catalog backup taken during a live move.** Use the interrupted move ID
from the backup. Pause it if it was copying. Keep the existing pause if
already prepared or reconciling. Choose a fresh recovery UUID and save it.
For example, with the original PostgreSQL store restored alongside the
catalog, configure PostgreSQL and run

```sh
munarium-server originals pause --move "$move_id" --older-writers-fenced yes
munarium-server originals status
munarium-server originals restore --abandon "$move_id" --move "$recovery_id" --parallelism 8
munarium-server object-check --mode presence --report "$report_directory"
```

**New store lost during a restore.** Return to the original file root or
a faithful replacement. Use the interrupted restore UUID and a fresh
recovery UUID. Leave the restore pause in place. A restore commits its lists
with its final store address. If that commit did not happen, supply the
holds file again. Include exceptions for objects still missing from the
recovery store and omit any empty file option.

```sh
munarium-server originals status
munarium-server originals restore --abandon "$restore_id" --move "$recovery_id" --parallelism 8 \
  --declared-by "$operator" --holds holds.tsv --exceptions missing.tsv
munarium-server object-check --mode presence --report "$report_directory"
```

Both procedures check the entire store, even when the address is unchanged.
Only the original PostgreSQL store or the unchanged external store with its
matching marker can have unreferenced uploads. The command lists their
names and byte counts. It refuses any such object on a replacement store
and any conflict with a recorded path or identity. For nonempty uploads,
a digest matching a denial, purge, hold, loss, erasure or open DELETE also
blocks recovery, even if a readable original has the same bytes. A match
only to a readable original at another path in the same tenant appears
in the report and allows recovery. Empty uploads match only by path.
A later live move checks for extra objects only at its destination.
A database
restored to an earlier time cannot tell whether someone uploaded those
bytes after the restore point and then lawfully erased them. Compare the
list with every erasure since that point before admitting traffic. Keep the
list for comparison with future erasures of the same paths or bytes. The
command removes nothing.
Holds, denials, authorized deletions and loss or erasure declarations
already committed by a Server or a completed restore still apply.
Leave those records out of the new lists. For any additional missing bytes, repair the store or
supply the documented holds and exceptions after verifying each listed ID.
A failed comparison leaves registration, reads and writes blocked. Repeat
with both saved IDs, the same destination and the same holds and exceptions
files after any interruption. For an external source without a marker,
the store owner must first check and clear any reported leftovers using
the owner procedure.
If the recovery destination was wrong or is itself lost, configure an
intact copy. Run the same command using the interrupted recovery ID as
the argument to `--abandon` and a new UUID for `--move`. Use the new
UUID for resume. This replaces the open recovery and preserves every
outstanding obligation.
Once the report is checked, resume with
`munarium-server originals resume --move "$recovery_id"` and complete
step 4 above before serving traffic.

`originals status` lists the abandoned target and its outstanding copies.
The count covers the pages recorded before interruption. Account for the
whole abandoned copy, including any unrecorded pages and partial uploads.
Abandonment removes no bytes and closes no obligation. Use the retirement
procedure for those copies. If a store is permanently lost, only an
explicit recorded declaration of loss can close its obligations.

## Deleting data

There is no delete API, deliberately. Physical removal of index data is the
DBA runbook, and its ["And the blobs"
section](../ops/index-deletion-runbook.md#6-and-the-blobs) covers the part
this guide's backends make real: dropping partitions and `sources` rows never
touches the document bytes, and each backend has its own sanctioned cleanup
path when a change ticket genuinely requires document destruction.

## See also

- [loading-corpora.md](loading-corpora.md) — what a source is, the
  filename-is-identity rule, and the per-corpus loading tiers.
- [README env table](../../README.md#configuration-env-vars) — the normative
  variable-by-variable contract.
- [security-posture.md](../security-posture.md) — the credential posture in
  the context of the whole trust model.

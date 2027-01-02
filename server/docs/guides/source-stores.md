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
use a file store. Apply migrations through 0155 to that copy first. Use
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
| `s3` | Set `ENDPOINT` and `REGION`. Use path-style addressing. Supply `ACCESS_KEY_ID` and `SECRET_KEY_REF` together or use the ambient chain. |
| `az` | Set `ACCOUNT` and `ENDPOINT`. Use managed identity with optional `CLIENT_ID`, or set `SAS_REF`. |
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

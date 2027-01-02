# Source denial and PostgreSQL original cleanup

[Original downloads](../api/rest.md#download-an-original) recheck denial even
for a range and return `evidence-expired` to a cleared reader when the bytes
are unavailable. A cleanup hold only prevents erasure. Migration 0108 adds
`original_reads`, recording tenant, uid, collection, source, digest, index,
publication where known, requested range and outcome. An `authorized` row
records permission to release verified bytes before transmission. It cannot
prove that the caller finished reading. The interaction record counts streamed
bytes without recording the original itself.

Source retention is an explicit management action for a tenant's stable logical
path. It is separate from runbook soft removal and sealed-evidence retention.
The default remains retained and readable under existing endpoint authority.

`POST /v1/source-retention` accepts `{"path":"fictional/report.txt","action":"deny"}`.
The same operation is available through native `ServerApiService` and all four
generated SDKs. Only management credentials may change or list these records.
Paths use the existing 1–1024-byte source validation; `evidence/` is reserved.

| Action | Effect |
|---|---|
| `deny` | Permanently deny this path, including replacement content at the same identity |
| `deny-and-erase-pg-original` | Deny and durably enqueue deletion of the PostgreSQL original bytes and linked extraction cache entries. Requires an existing PostgreSQL source, including a recorded return to PostgreSQL as described below |
| `hold` | Preserve the original against this cleanup process; may precede source upload or denial |
| `release-hold` | Release that hold; does not release denial or recreate erased bytes |

If a source was denied after its address changed, the denial freezes that
address. After rollback, offline abandonment or a completed move, a closed
switch can still record a PostgreSQL copy of the same tenant, source ID
and path. PostgreSQL must be active and the copy must remain unretired.
The cleaner checks again under the path lock. Holds, shared ownership
and outstanding copies still block cleanup. Request erasure of the
recorded PostgreSQL original before retiring its external copies.

The retention response appends `external=` and the outstanding store
identities to `cleanup_blocked`. The `originals status` report lists these
identities in `outstanding_external_stores`. Follow the owner procedure for
each external location. Removing the PostgreSQL bytes alone cannot
confirm that those copies are gone.

There is no undeny operation. A hold never grants access and cannot be placed
after original cleanup completed. Non-PostgreSQL originals support denial, but
their erasure requires a separate storage-owner procedure; this API refuses to
claim that its PostgreSQL cleaner erased them.

A source hold blocks this cleaner; it does not make source revisions immutable
or prevent ordinary replacement uploads while the source remains readable.

## Read and rebuild behavior

Denied content returns `source-denied` (HTTP 410, typed/native gRPC
`FAILED_PRECONDITION`) through supported source metadata and sample reads,
retrieval, original-publication authorization and checked-answer composition.
An affected collection and its vocabulary remain unavailable until a permitted
index version becomes active. Legacy shape scopes continue to refuse reads
while they contain a denied source.

Starting in Server 1.5.3, rerun the runbook that binds the collection by
filename prefix or media type. The build skips denied matches and records them
in the version manifest under `retention_exclusions`. Each entry maps the
tenant-local retention record's source ID to its logical path. A build that
excludes every eligible source can activate an empty index. Its Datastore
artifact verifies that the record and lexical indexes are empty. After cutover,
search uses the permitted corpus. When the new version records different
retention exclusions, cutover clears the collection vocabulary and its phrase index in the same
transaction. Regeneration uses permitted sources. Semantic indexing excludes denied sources when selecting
chunks for embedding.

Explicit bindings, including content hashes declared in the runbook, still
refuse rebuilds with `source-denied`. For bindings created before 1.5.3, the
runbook records matching binding origins when it resolves sources. Earlier
bindings without a recorded origin or a matching selector continue to refuse
rebuilds. Index versions built with a now-denied source remain unavailable
through retained pins, exports and rollback after a successful rebuild. Datastore
backfill reports retired versions refused by retention as `retention-unavailable`.
Those versions require no artifact for rollout. The current version still needs
to pass its retention and artifact checks.

In an [index in parts](../guides/datastore.md#indexes-in-parts), the next
version after a denial keeps no part that holds the denied document. Its other
documents are written again without it. The older artifact stays in storage,
and no permitted version reads it. See
[index files with erased passages](#index-files-with-erased-passages).

The check reads durable state outside artifact caches. Warm L0, reopened L1,
cold hydration and historical/retired pins cannot bypass it. Source reads,
replacement uploads, direct builds and mirror/backfill exports also enforce the
denial. PostgreSQL triggers serialize original writes and new bindings with the
denial, closing in-flight resurrection through those tables.

Existing sessions recheck denial before new model work; sessions containing a
denied source in recorded hits cannot be reused or fetched through the public
session transports. New answers recheck their referenced sources. Requests that
already passed a check may have sent data to a provider or caller before a
concurrent denial: drain in-flight work when a strict cutover is required.
Delivered copies cannot be recalled.

An [answer trace](../api/rest.md#answer-trace) keeps activity metadata
when a cited source is denied. It marks the stored question, answer and
passages as withheld even for a reader with collection clearance.

## Cleanup, shared ownership and holds

Denial and `pending` cleanup commit before deletion. Each PostgreSQL-backed
Server checks up to 32 pending records every 60 seconds, oldest first. A hold
or more than one collection binding keeps cleanup pending with `cleanup_blocked`
equal to `hold` or `shared-source`. Shared-owner reconciliation is an explicit
operator responsibility, not an automatic cascade. Failed transactions remain
pending and are retried; `storage-error` identifies a failed sweep without
publishing database error text.

A write pause or outstanding original location sets `cleanup_blocked` to
`move-cleanup-pending` when no hold or shared owner already blocks removal.
Once denial takes effect, linked extraction cache entries can be removed
independently under the same hold and ownership checks. Evidence byte
purges also wait for the pause to end. A purge request records work to do.
Retirement must check holds and owners again before deleting bytes.

Deleting `source_blobs` bytes and marking
`completed` share one transaction and the same path lock used by holds and
cache access. A hold that wins the race protects the bytes;
a hold after deletion is refused. A failed delete commits neither completion
nor byte removal. Startup/restart rediscovers pending jobs. The sweep interval
is not an erasure deadline: holds, shared owners, failures and backlog can delay
completion indefinitely.

`completed` covers **PostgreSQL original bytes and linked extraction cache
entries**, including entries used by earlier source revisions. Catalog
metadata, PostgreSQL chunks/embeddings, immutable datastore artifacts and their serving caches,
vocabulary generations, session/audit history, ledger/evidence, logs, exports,
provider copies, replicas and backups remain under their own inventory policies.
Trusted management audit views may retain historical session/interaction content;
retention is not permission for a data-plane read. No all-copy erasure or
regulatory retention claim is made. Existing sealed-evidence holds/purge ordering
are unchanged; source controls cannot target its reserved namespace.

## Index files with erased passages

An index file in the artifact store is never changed. So after
`deny-and-erase-pg-original` the passages of the document stay in the files of
each index version that has the document, until
[Server removes these files](../guides/datastore.md#removal-of-unused-index-files).
They wait for the recovery window, because a restored database still needs them.

To see what is left, run this command with the same environment variables as a
Server. It only reads:

```console
munarium-server erased-index-files
```

It writes one line of JSON for each artifact, with its version, its size, the IDs
of the documents and what it waits for. The exit status is 0 if there is none and 3 if
there are some.

| `stays` | What ends it |
|---|---|
| `hold` | The end of the hold on the document |
| `active` | A new index version. Server does not start the build by itself, because embeddings can cost money |
| `old` | The end of `MUNARIUM_DATASTORE_RETIRED_RETENTION`, then of the recovery window. Without a recovery window the files stay. They also stay if sessions never expire and the retention is not set |
| `given-up` | The end of the recovery window, with its day in `waits_for` |

In mode `postgres` Server removes no index file. Run the command with the
`MUNARIUM_RETRIEVAL_MODE` of the Server: for `old` and `given-up` it then names
the mode in `waits_for`, and not the window or the retention.

The report names every artifact that can have such passages. In an index in parts
the document is in one artifact only, and the database does not know in which one.
`documents` is null for a version of which nothing tells any more which
documents it had. Copies that the object store keeps as earlier versions, caches
of Servers and backups are not in the report.

## Restore, upgrade and rollback

`GET /v1/source-retention` returns up to 100 records and `next`; pass that value as
`after` until `next` is null. Export every page to an independently protected
operational record before backups/restore. The journal has no automatic expiry.
It contains tenant-scoped source identities, paths, policy state and timestamps,
not source text. Apply the same protection to this export as to source metadata.

Keep a restored instance isolated. Replay holds first, then `deny` for every
denied path, and requeue original cleanup where required and supported by the
restored backend. Verify the complete exported journal before serving. Replaying
the same actions is safe; `completed` in an old journal is not proof that restored
bytes are still absent. If the authoritative journal is missing or incomplete,
the restore cannot satisfy the denial contract and must remain isolated.

Migration 0040 is additive. Upgrade and drain **all** readers, workers and writers
before relying on denial; older binaries do not enforce every read path. After
activation, roll forward or use a compatible binary. Never drop journal rows or
disable triggers to perform a rollback. Database-owner access and direct access
to retained object artifacts remain trusted operational boundaries.

## Evidence

The store fixtures test holds, shared owners, real delete failure/rollback,
idempotent retry, hold-versus-cleanup races, cross-tenant isolation, resurrection
denial, application kill/restart with PostgreSQL alive, and a controlled restored
state followed by journal replay. The retrieval fixture covers warm and cold
caches, retired pins, shared collections, rebuild exclusions and refusal of
rollback to an affected version.
Server fixtures cover REST/native management authority, typed/public session
denial, retained audit history and zero provider calls after denial.

These local/CI fixtures do not qualify database crashes, power loss, cloud object
erasure or an actual operational backup restoration. Those require separately
owned environments and evidence.

## Cleanup after moving originals

Denial applies immediately to every copy. A pending PostgreSQL erasure
remains pending while an old location, an unverified transfer or an
interrupted upload can still hold bytes. Check the IDs and both counts
in `originals status`. For denied external originals the storage owner
must remove the copies, versions and upload parts. Follow the
[retirement procedure](../guides/source-stores.md#retiring-copies-after-a-live-move).
A hold still prevents confirmation. The active store never receives
a retirement record. Only the ordinary PostgreSQL cleaner reports
`completed`, after the other copies have been accounted for and
the original PostgreSQL bytes removed. A denied source stays denied.

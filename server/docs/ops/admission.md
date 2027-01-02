# Admission by work class

Each Server instance admits at most `MUNARIUM_MAX_CONCURRENCY` in-flight requests
per plane: one ceiling for REST `/v1/` and `/v1.2/` requests on the main port, and
a separate one for typed gRPC `/mmp.v1.*` calls. A request that cannot be admitted
is shed at once with 503 `overloaded` and `Retry-After: 1` on REST, or
`RESOURCE_EXHAUSTED` with the `overloaded` reason on gRPC. Nothing queues. Health,
readiness, metrics, the console and the unversioned pages are never admitted or
shed.

This page describes the work classes added for ClearView R7/B3
([design](../design/airk-analysis.md#r7), [route inventory](../design/phase3-inventory.md#b3-t2-classification-proposed)).

[Tenant and application quotas](quotas.md) share an allowance across
replicas. Exhausting it returns HTTP 429 with the quota name and a wait
time. Admission controls the work in flight on this instance. Exhausting
its slots returns HTTP 503 with the overloaded problem type. A request
that passes its quota check can still be shed at admission.

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `MUNARIUM_MAX_CONCURRENCY` | 128 for each processor, at least `512` | Every class together, per plane per instance. |
| `MUNARIUM_CONTROL_RESERVE` | `0` (off) | Slots per plane carved out of the ceiling for control operations. The ordinary capacity becomes `MUNARIUM_MAX_CONCURRENCY - MUNARIUM_CONTROL_RESERVE`. |
| `MUNARIUM_HEAVY_CONCURRENCY` | Three quarters of the ceiling if none of the three is set, otherwise `0` (off) | Heavy requests in flight per plane. Heavy work also holds an ordinary slot, so the bound sits inside the ordinary capacity. |

The default ceiling also stays within the [audit memory](#memory-for-large-requests-and-replies),
at 68 KiB for each request on both planes. 128 MiB allow 963 slots per plane,
so more processors need more request memory as well.

If you set any of the three, Server changes none of them. With
`MUNARIUM_MAX_CONCURRENCY` alone there is one pool per plane of that size.
Before 1.7.0 heavy requests could take every slot. Set
`MUNARIUM_HEAVY_CONCURRENCY=0` to allow that again.

Startup fails with a `config error:` line and exit status 2 when:

- `MUNARIUM_CONTROL_RESERVE` is not smaller than `MUNARIUM_MAX_CONCURRENCY`. A reserve
  must leave at least one ordinary slot, so one reserved slot on a one-slot plane is
  rejected.
- `MUNARIUM_HEAVY_CONCURRENCY` exceeds the ordinary capacity.
- Either value is not a non-negative integer. An empty value means 0.

The same values apply to each plane separately. The defaults are a starting
point, so measure with your own load. The settings are read once at startup.
Server has no live reconfiguration, so a limit is never lowered under in-flight
work. A restart applies a new value to new requests.

## How a request is admitted

1. For a request with a body, Server checks credentials, route permissions
   and the declared length before trying an ordinary slot. Bodyless REST
   requests still try the ordinary slot first. The gRPC bridge uses one
   REST slot for its mapped operation.
2. A heavy request needs a heavy token as well unless `MUNARIUM_HEAVY_CONCURRENCY`
   is 0. Without one it is shed even if ordinary slots are free. Heavy work never
   uses the reserve.
3. A control request that finds no ordinary slot, on a plane with a reserve,
   authenticates and checks the role its own handler requires. Only when that
   check passes does it take a reserved slot. A caller without that authority is
   shed exactly as it would be without a reserve.

Held ordinary and reserved slots together never exceed `MUNARIUM_MAX_CONCURRENCY`.
Handlers still check resource permissions after admission. For example,
`POST /v1/search` admits credentials eligible for at least one search form.
The filter inside the bounded JSON determines the final permission check.
The platform peer and tenant are checked before accepting a record. Its
signed operation and delegation chain are checked after decoding. An evidence upload
checks its grant before accepting the file. Only verified bytes can spend the
grant, and the final check still enforces expiry and single use.

## Memory for large requests and replies

Set `MUNARIUM_REQUEST_MEMORY_BYTES` to a positive integer in bytes. Each process
shares one pool across REST, gRPC and MCP. It also accounts for Matrix reply
buffers and evidence reads. A buffered request with a declared length
reserves before collection. For an unknown length the reservation grows
before each frame is retained. [Raw evidence uploads](#raw-evidence-uploads)
reserve disk while receiving data and memory when publishing it.
If the reservation fails, Server returns `overloaded` before the operation
runs. The client can repeat the same request after `Retry-After`. A
reservation lasts until the last owner releases the bytes, including on
cancellation or disconnect.

Some reads can have large replies whose largest size is known before the work.
They reserve that size first, and are refused if it does not fit:

| Call | Reserved | What makes it smaller |
|---|---|---|
| `GET /v1/reports/audit` with `bodies=true` | The rows and the JSON of a page of `MUNARIUM_REPORT_AUDIT_BYTES`, and one batch of rows with captures of `MUNARIUM_INTERACTION_BODY_MAX` | `limit` |
| `GET /v1/evidence/{id}/rows` | The rows and the JSON of the page, from the sealed table | `limit` |
| `GET /v1/answer-feedback`, `GET /v1/vocabulary-proposals` | Twice the records of a page at `MUNARIUM_CURATION_MAX_RECORD_BYTES` each, where a page ends at 2 MiB, and one batch of records | `limit` |
| `GET /v1/reviews` | For each item, `MUNARIUM_CURATION_MAX_RECORD_BYTES` and its last action | `limit` |
| MCP `tools/call` | `MUNARIUM_MCP_RESULT_MAX_BYTES`, if that is above 2 MiB. A reply that the tool reads inside Server counts only above that | The setting |

The reservation shrinks to the real size when the reply is ready. A size that
is larger than the whole pool can never fit. Such a call gets 413
`result-too-large` without `Retry-After`, and the detail names the size, the
pool and what makes the reply smaller. `munarium_request_memory_replies_above_total`
counts replies that were larger than their reservation. It should stay at zero.
Records that were stored while `MUNARIUM_INTERACTION_BODY_MAX` or
`MUNARIUM_CURATION_MAX_RECORD_BYTES` was larger can raise it.

Other reads return as much as there is, for example facts, findings or digests
of a version, a session with its turns, a vocabulary, or the lists of
collections, runbooks, drafts, providers and prices. Server reserves their memory in
steps of 1 MiB while it writes the reply, twice each step, because the rows are
still in memory. If a step does not fit, the read ends with the same 503
`overloaded` and everything is released. Nothing of the reply has been sent
then. A native gRPC reply reserves twice its encoded size before it is encoded.

Facts, findings and composed contexts are also counted while their rows arrive
from PostgreSQL, and the reply beside them. A read that does not fit therefore
ends before the rest of its rows is in memory. In memory a row takes more than its
text, so these reads reserve more than twice the size of their reply. A read of
facts without `scope_prefix` and `limit` reads all claims of the version and its parents.
A context does the same unless the version has stored digests and the call gives no
`as_of_seq`. Only then does a smaller `fact_limit` need less memory.

Every other finished reply, and the reply of every write, is charged even when
it takes the total above the limit. Server delivers that reply and records the
interaction. New large requests must fit in the remaining space.

Requests and replies of up to 2 MiB are not charged. `small_bodies_bytes` in
`GET /v1/reports/scale` shows what they take at most, if every request slot of
REST and gRPC holds one. Leave room for them beside the pools.

Audit records have a pool of their own, `MUNARIUM_AUDIT_MEMORY_BYTES`. The
default is one eighth of the request memory and at least 128 MiB, which is
also the value without a container limit. The smallest value is 16 MiB.

Four caches keep results in memory outside these pools. Each has its own limit
in bytes and drops the entry that was unused for longest:

| Cache | Setting | Default |
|---|---|---|
| Embedding responses, so that an unchanged text is not sent again | `MUNARIUM_EMBEDDING_CACHE_BYTES` | One eighth of the request memory, at least 64 MiB |
| Results of shape validation | `MUNARIUM_VALIDATION_CACHE_BYTES` | One sixty-fourth of the request memory, at least 8 MiB |
| Verified evidence tables, for further pages of the same table | `MUNARIUM_EVIDENCE_CACHE_BYTES` | One quarter of the request memory, at least 288 MiB |
| [Open Datastore indexes](../guides/datastore.md#memory-of-open-indexes), only where Server reads them | `MUNARIUM_DATASTORE_L0_BYTES` | One quarter of the request memory, at least 256 MiB |

Zero turns a cache off, except that the index used last stays open. Every replica has its own caches, and
a smaller cache only repeats work. `GET /v1/reports/scale` and the Health page
show what each cache keeps, its limit, and whether request memory, audit
records and full caches together fit into the container. If they do not, Server also warns in
its log at startup. The container must hold small requests and the program
itself as well, so leave room above that sum.

Different evidence tables load at the same time. The load of a table reserves
twice its size from the request memory. Everyone who asks for the same table
meanwhile waits for that load and reserves only the page. Server verifies and
parses as many tables at once as it has processors, apart from other requests.

Matrix JSON replies have a separate 1 GiB ceiling. Matrix management keeps
its smaller 4 MiB limit. The evidence of a session turn waits for room, twice
its size, at most `MUNARIUM_REQUEST_IDLE_SECS` and never past the deadline of
its layer. If Matrix declares the length, the whole reply is reserved before its
first byte is read. Without room in time, or if twice the size is more than the
whole pool, the layer is refused with `source-unavailable`, like an unreachable
Matrix, and the message names the limit. A data view whose selections get no
room is left out, as if Matrix did not answer. The pool never changes a completed
Matrix management operation, which includes the verification of data views, into
an admission refusal.

The default is half the finite Linux cgroup memory limit, with a 1 GiB floor.
In a container below 1 GiB the floor is the container's whole limit.
Server uses 1 GiB when the limit is unavailable. The `request.memory_bytes`
row of [GET /v1/limits](../api/rest.md#server-limits) shows the effective
default, value and source (`container`, `upgrade_floor`, `default` or `environment`).
The floor allows a 256 MiB native ingest to hold the decoded files,
about 342 MiB of base64 and a 256 MiB file copy, or to decode the wire and
owned messages together. A streaming upload can hold two 256 MiB message
buffers. The document itself
[waits in a file](#large-documents). The individual route limits still apply.
The native ingest example needs about 854 MiB, so it cannot fit alongside
a 256 MiB build reservation in a 1 GiB pool.

A [spooled direct build](../guides/datastore.md#postgresql-direct-build-preparation)
reserves its configured preparation bytes in this pool before claiming work.
Build preparation can hold at most half the pool. Requests can use the entire pool when
no build needs it. A waiting builder gets first use of its share as buffers
are released. A new large request that would take those bytes receives
`overloaded`. Completed replies still count even when they exceed the limit.
A waiting job stays pending without taking a lease. Draining withdraws the
waiter. The reservation ends when the last worker releases it, including
blocking extraction or spool writes that finish after cancellation.
Disabling the spool leaves request admission unchanged.

[Document extraction](../guides/document-intelligence.md#large-document-jobs)
has a separate charge, even during a spooled build. It can exceed half
the pool. The previous isolated child alone can use 512 MiB and the new
default is 2 GiB. A 1 GiB pool cannot admit the larger isolated profile.
Budget at least 3 GiB for a full-size isolated PDF or workbook and
3,328 MiB for a full-size Word body and input. Keep room for concurrent
requests and the rest of the process. The worker takes its entire
reservation before parsing. A running extraction can leave too little room for
a large request, which receives `overloaded` until capacity returns.
A waiting extraction holds no partial reservation and can finish before a
new builder takes a preparation slot.

For an [inline seal](../api/rest.md#upgrading-request-limits) with an
N-byte JSON body above 2 MiB, REST reserves N for the body, N for parsed
JSON and twice `3 × ceil(N / 4)` for decoded bytes and storage. At the
13,281,964-byte ceiling the charge is 46,486,874 bytes. The named gRPC
bridge retains the protobuf message in place of the REST body. With its
full parameter allowance the charge can reach 46,552,410 bytes. Each
transport fits 23 such seals in an otherwise idle 1 GiB pool. These
figures describe reservations, not resident process memory.

Size the container for the process, caches, builds, ordinary requests and
transport buffers as well as this pool. Ordinary buffers up to 2 MiB use
their own working allowance. At 512 slots per plane a single such buffer
per occupied slot can total 1 GiB per plane. Health checks never use the
large pool. The public sign-in form has a separate 65536-byte ceiling.
In a container below 2 GiB the default leaves little for the rest, so set
the pool yourself and consider lower concurrency. For example, with 4 GiB available and 3 GiB needed
for other work and headroom, set `MUNARIUM_REQUEST_MEMORY_BYTES=1073741824`.
Check [reserved bytes and refusals](../observability.md) under real load.
These counters measure buffer reservations. They exclude allocator overhead,
the kernel, persistent caches and the rest of the process.

## Request bodies that stop arriving

A REST, gRPC or MCP request takes its slot and memory before its body has
arrived. A request of the console takes memory only. Server waits up to
`MUNARIUM_REQUEST_IDLE_SECS` for the next part of that body, 60 seconds by
default. Then it refuses the request with 400 `invalid-input`, names
`request.idle_seconds`, and gives back what it took. Send the whole request
again.

Each part that carries data starts the time again. Empty parts do not. An
upload may therefore take as long as it needs while data keeps arriving, and a
client that sends very slowly keeps its slot. Raise the value for clients whose
connection can be silent for longer. Lower it to free slots sooner. The
minimum is 1 second and there is no maximum. A proxy in front of Server can
have a shorter time of its own.

gRPC returns `INVALID_ARGUMENT` with the same name. In a streamed upload the
time runs only while Server waits for the client. A reflection stream has no
such limit, because it holds no slot while it waits.
[Raw evidence uploads](#raw-evidence-uploads) over REST have their own fixed
times.

## Classification

Classes come from explicit allowlists in
[`admission.rs`](../../src/munarium-server/src/admission.rs), keyed on the HTTP
method plus the route template, or on the full gRPC method path. Every other route,
including any route added later, is ordinary and can never take a reserved slot.

**Control (eligible for the reserve)**

| Operation | Role checked before a reserved slot |
|---|---|
| `PUT /v1/retrieval-rollout` | `rw` |
| `POST /v1/index-build-jobs/{job_id}/cancel` | `rw` |
| `POST /v1/index-artifacts/{index_version_id}/promote` | `rw` |
| `POST /v1/access-tokens/{jti}/revoke`, `AdminService.RevokeAccessToken` | `mgmt` |
| `POST /v1/collections/{id}/inference/rollback` (calls no inference endpoint; [inference endpoints](../guides/inference-endpoints.md#roll-back)) | `mgmt` |
| `GET /v1/index-build-jobs/{job_id}`, `GET /v1/retrieval-rollout/{scope_kind}/{scope_id}`, `GET /v1/index-artifacts/{index_version_id}` | any authenticated static-token role |

Under `MUNARIUM_AUTH_MODE=disabled` every role check passes, as it does in the
handlers.

**Heavy (bounded by `MUNARIUM_HEAVY_CONCURRENCY`)**

- REST: `POST /v1/indexes/{shape_ref}/build`, `POST /v1/runbooks/{name}/runs`,
  `POST /v1/runs/{run_id}/steps/{ordinal}/approve`,
  `POST /v1.2/collections/{id}/vocabulary/refresh`,
  `POST /v1/index-artifacts/{index_version_id}/rebuild`,
  `POST /v1/index-artifacts/{index_version_id}/verify`,
  `POST /v1/index-artifacts/backfill`, `POST /v1/sessions/{id}/turns`,
  `POST /v1/sessions/{id}/turns/stream`, `POST /v1.2/answers`,
  `POST /v1/providers/{name}/complete`, `POST /v1/providers/{name}/embed`,
  `POST /v1/providers/{name}/inference-probe`,
  `PUT /v1/sources`, `POST /v1/ingest`, `POST /v1/ingest/batch`,
  `POST /v1/ingest/bulk`, `POST /v1/ingest/bulk/manifest`,
  `POST /v1/ingest/bulk/{bulk_id}/parts`, `POST /v1/ingest/bulk/{bulk_id}/seal`,
  `POST /v1/ingest/bulk/{bulk_id}/cancel`, `POST /v1/ingest/bulk/{bulk_id}/chunk` and
  `PUT /v1/evidence/{evidence_id}/bytes`.
- Typed gRPC: `IngestService.PutSource` and `IngestFiles`, `ProviderService.Complete`
  and `Embed`, `RunbookService.RunRunbook` and `ApproveStep`, and `SessionService.Turn`.

Run-step approval is heavy, not control, because approval resumes the run inline.

The native gRPC bridge, `ServerApiService`, replays each call through the REST
router. A bridged call is charged one REST slot and no gRPC slot, and takes the
class of its REST route.

## Metrics

| Metric | Labels |
|---|---|
| `munarium_admission_total` | `plane`, `class` (`ordinary`, `control`, `heavy`), `slot` (`ordinary`, `reserve`) |
| `munarium_admission_shed_total` | `plane`, `class`; every shed is also counted in `munarium_load_shed_total` |
| `munarium_admission_slots`, `munarium_admission_slots_in_use` | `plane`, `pool` (`ordinary`, plus `reserve` and `heavy` when enabled) |

No metric carries a tenant, user or route label. The same pool usage, per
replica, is in `GET /v1/reports/scale` and on the console Health page
([replica diagnostics](clustering.md#replica-pool-and-queue-diagnostics)).

## Known limits

- The console's `/admin` pages and actions stay outside the capture
  middleware's admission, with one exception. The console run-step approval
  confirmation (`POST /admin/runs/{run_id}/steps/{ordinal}/approve/confirm`)
  runs the same inline resume as the REST approval, so it admits itself as
  **heavy** on the REST plane: an ordinary slot plus, when
  `MUNARIUM_HEAVY_CONCURRENCY` is on, a heavy token, and never the control
  reserve. It is admitted after its own role, view-only, CSRF, typed-id and rw
  credential checks and before any store read, and holds the slot until the
  resume finishes. Without a slot it answers 503 with `Retry-After: 1` and an
  "overloaded" notice, approves nothing, and counts in
  `munarium_admission_shed_total{plane="rest",class="heavy"}` and
  `munarium_load_shed_total` like a shed `/v1` request. The list is
  `CONSOLE_HEAVY` in `admission.rs`. The review pages are reads and are never
  admitted.
- A gRPC slot is released when the response head is returned, as in v1.4; a REST
  streaming turn holds its slot until the stream ends.
- The heavy list comes from traced call sites, not from measurement.

## Temporary disk for original downloads

`MUNARIUM_DOWNLOAD_DISK_BYTES` sets a positive byte count per Server process.
Original downloads, raw REST evidence uploads and
[large documents](#large-documents) share it. Add the selected download ranges,
the full manifest lengths of simultaneous uploads and the sizes of the large
documents that arrive at the same time.
For example, ten 64 MiB uploads and five 8 MiB ranges need at least 680 MiB.
The default is 137,438,953,472 bytes (128 GiB), enough for 512 default REST
slots at 256 MiB each. The gRPC `DownloadOriginal` bridge uses the same
REST slots. Server counts each request once and preallocates no files.
The Helm chart sets 16 GiB for each Server pod
([`downloadDiskBytes`](../../deploy/helm/munarium/README.md#temporary-disk)).

The files go to the system's temporary directory: `TMPDIR`, or `/tmp` if it
is unset. With a read-only root filesystem, mount a writable volume there.
Without one, uploads and downloads fail with HTTP 500 `storage-error`.

Check `download.disk_bytes` in `GET /v1/limits`. When several processes use
one volume, budget for the sum of their limits, filesystem overhead and
other users of that volume. The limit counts file contents. It cannot
guarantee free space on the volume.

After checking access, Server reserves the full length of the requested
range before opening its temporary file. A request that does not fit gets
503 `overloaded` with the limit name and value. Try a smaller range or
wait for other readers to finish. A failed check, completion or disconnect
closes the file and releases its reservation once any pending file operation
finishes. The file is anonymous. The operating system closes its handle on
process exit. A new process starts with no reservations and never sweeps
another process's files.

## Raw evidence uploads

For `PUT /v1/evidence/{id}/bytes`, Server checks access, the grant and the
request size cap. If `Content-Length` differs from the manifest length,
Server returns 409 `evidence-hash-mismatch` before reserving upload quota
or disk. Correct the length and retry with the same grant while it is valid.

Server reserves the manifest length from [shared disk](#temporary-disk-for-original-downloads)
before reading any data. If that space is unavailable, the response is 503
`overloaded` and names `download.disk_bytes`. Wait for `Retry-After`.

Send data at least once every 60 seconds and finish within 540 seconds.
A 256 MiB artifact needs about 0.5 MB/s on average. Allow extra time for
network delays. Empty frames do not reset the idle timer. A timeout returns
400 `invalid-input` with `evidence.upload_idle_seconds` or
`evidence.upload_seconds`. A timeout or disconnect releases the quota hold
and closes the private file once pending disk work finishes. Restart the
PUT from byte zero while the grant is still valid.

Server checks the length and digest as it writes the anonymous file.
What happens next depends on where originals are kept:

- **File store.** Server copies the verified content in pieces of 1 MiB and
  reserves memory for one piece. The size of the artifact does not matter.
  The copy is a private file beside its destination and gets its name only
  when it is complete. Keep room on that volume for the largest artifacts
  that arrive at the same time. If Server stops during the copy, a file with
  the name `<destination>#<number>` can remain. It is never read, and you can
  delete it when no Server is writing.
- **Azure Blob, S3 and GCS.** Server sends the verified content in parts of
  8 MiB and reserves memory for one part. The object appears only when all
  parts are complete. On S3 and GCS, Server removes the parts of an upload
  that fails or is interrupted; Azure removes them after a week. If Server
  itself stops, S3 and GCS keep the parts and charge for them, so
  [set a rule that removes them](../guides/source-stores.md#parts-of-unfinished-uploads).
- **PostgreSQL.** Server sends the verified content in pieces of 8 MiB and
  reserves memory for one piece. The artifact becomes visible when its
  transaction commits. See [large originals in PostgreSQL](#large-originals-in-postgresql).

Server checks access, quota and grant again. If the store refuses the copy
before the grant is used, retry with the same grant. A storage failure after
the grant has been spent leaves it spent. Artifacts that fit into one piece,
inline seals, the unary bridge and gRPC keep their existing buffering and limits.

## Large documents

With the file store, Azure Blob, S3 or GCS, `PUT /v1/sources` and the gRPC
stream `IngestService.PutSource` take documents of up to 1 GiB. Set
`MUNARIUM_DOCUMENT_BYTES` to a value from 268435456 (256 MiB) to 5368709120 (5
GiB) to change this. PostgreSQL and the memory store take up to 256 MiB.
`document.bytes` in `GET /v1/limits` shows the value in effect.

Where a document waits while it arrives depends on the store of originals:

- **File store, Azure Blob, S3, GCS and PostgreSQL.** A document that fits into
  one piece of the store stays in memory: 1 MiB for the file store and 8 MiB
  for the others. A larger `MUNARIUM_INTERACTION_BODY_MAX` raises this size. A
  larger document goes to an anonymous temporary file, which takes its space
  from the [shared disk](#temporary-disk-for-original-downloads). Server then
  copies it to the store piece by piece, as it does for
  [raw evidence](#raw-evidence-uploads), and reserves memory for one piece.
- **Memory store.** Server keeps the whole document in memory.

If the disk space is unavailable, the response is 503 `overloaded` and names
`download.disk_bytes`. Nothing was stored. Wait for `Retry-After` and send the
document again. Server reserves the space for a declared `Content-Length` with
the first data, and for a document without one as it grows. A gRPC message
still needs memory for itself, so send a large document in many small chunks.

The JSON routes `POST /v1/ingest`, `/v1/ingest/batch` and `/v1/ingest/bulk`,
`IngestService.IngestFiles` and the unary bridge keep whole documents in memory.
Their requests stay at `upload.bytes`, 256 MiB.

Before you send documents above 256 MiB:

- **Update every Server.** As long as one runs that does not support them,
  Server refuses such a document with 400 `invalid-input` and names that Server.
  Before you go back to an earlier release, remove these documents, or make sure
  that its Servers have the memory to load each of them whole.
- **Check the disk and the time limits.** The temporary volume needs room for all
  large documents that arrive at once. The client gets its answer only after
  Server has copied the document to the store, so a proxy must allow that time.
- **Check the memory for index builds.** A build loads a document as a whole.
  Above 256 MiB it first waits until `MUNARIUM_REQUEST_MEMORY_BYTES`
  has room for the document, and then needs the memory for its
  [extraction](../guides/document-intelligence.md#large-document-jobs). If it
  never fits, the build treats it as a deferred document: it is stored and can
  be downloaded, but it is not in the index.
- **Check a [spooled direct build](../guides/datastore.md#postgresql-direct-build-preparation).**
  If you turned it on, it fails for a document above half of the memory of one
  source slot, as it already does for smaller ones.

## Large originals in PostgreSQL

PostgreSQL keeps an original as one value of at most 256 MiB. Server sends a
value above 8 MiB in pieces, but PostgreSQL itself needs memory for the whole
value while it stores it, up to twice its size. Each Server therefore limits
the large originals that it writes at the same time to half of
`MUNARIUM_REQUEST_MEMORY_BYTES`, and to at least one of the largest size.
Further ones wait for as long as any request waits for a connection. Large
reads and writes together use at most half of the connections of a Server.

Each of these writes holds its connection until the copy ends. If the database
has a `statement_timeout`, it must leave enough time for the largest original.
For many or larger documents, use the file store or an object store.

## PostgreSQL original reads

Even a one-byte range needs a full digest check. To avoid decompressing
the same prefixes repeatedly, PostgreSQL expands each compressed document
once. Participating replicas share an allowance of 256 MiB of original
content per database. Allow extra memory for PostgreSQL working copies.
A replica can stage reads on half its configured connections, rounded down
(five at the default of ten). Client delivery uses no database connection.

After normal request admission, readers wait in order for up to 15 seconds
for bytes and a connection. A large document can make a later small read
wait. Staging then has a separate 15-second deadline. The database may
enforce a shorter timeout. If capacity runs out, retry the read after
the delay in the 503 `overloaded` response. Choosing a smaller range saves
temporary disk space but still requires checking the full document.
Code Mode reads its table in the same way, without temporary disk space.

PostgreSQL disconnects a queue holder after five idle seconds and allows
up to 15 idle seconds during staging, with a 15-second limit on
unacknowledged TCP data on Linux and any shorter database limits preserved.

Waiting and staging together can take 30 seconds before any success status
or document bytes can be sent. That can exhaust a 30-second client timeout.
Set the client request timeout and the reverse proxy's upstream read timeout
to **at least 60 seconds**. Allow more time for transfer on slow links.
The Helm chart's gateway [sets no limit](../../deploy/helm/munarium/README.md#time-limits)
for a whole request.
The Server returns the connection before delivery. It checks retention and
authorization again before sending a successful response.

The warning `original read reached its time limit` includes `document_bytes`
and `phase`. For `admission`, reduce concurrent downloads and retry after
the specified delay. For `staging`, check database latency and temporary
disk throughput. If a document consistently takes longer than 15 seconds to
stage on this machine, every PostgreSQL attempt will return 503. Use object
storage for that document. Increasing the client timeout cannot extend the
Server's staging deadline. Changing the configured backend does not move
existing data.

During a rolling upgrade, older replicas do not participate in the shared
allowance. Leave room for their reads until all replicas have been upgraded.

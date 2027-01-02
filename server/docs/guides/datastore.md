# Deploying and operating Munarium Datastore

For [document filters](../api/rest.md#document-filters), PostgreSQL and
the datastore resolve sources from the same pinned index metadata: path,
media type and document date. A new artifact carries this metadata, so the
datastore needs no list of documents from PostgreSQL. For an artifact without
it, PostgreSQL supplies the list. The datastore restricts lexical and vector
candidates before each limit. An approximate vector index compares every
permitted passage when the filter keeps few of them, and otherwise follows its
graph until it has found enough permitted passages. It returns as many
candidates as an exact vector index. An index that cannot apply the
restriction refuses the request. A collection
selected for datastore serving never falls back to PostgreSQL on refusal.

Munarium Datastore serves retrieval from immutable search artifacts. PostgreSQL
continues to hold the ledger, collection and index metadata, artifact catalog,
bindings, jobs and rollout decisions. Raw documents remain in the configured
source store. Enabling Datastore does not replace either of those stores.

This guide covers the Server implementation shipped with `iokaio/munarium:1.0.0`:
configuration, local deployment, building and verifying artifacts, promotion,
serving, rollback and ongoing operation. For first-time corpus setup, complete
[getting started](getting-started.md) before following the local walkthrough.

## 1. Understand the storage and identity layers

| Layer | Contents | Operational treatment |
|---|---|---|
| PostgreSQL | Ledger, sources metadata, logical indexes, catalog, bindings and rollout state | Keep and back up; Datastore requires it |
| Source store | Original document bytes, selected by `MUNARIUM_SOURCE_STORE` | Preserve independently; `pg` keeps bytes in PostgreSQL |
| L2 artifact store | Sealed manifests and search-engine files | Durable storage, available to every serving replica |
| L1 local cache | Hydrated, verified artifact copies | Per-replica disk; can be rebuilt from L2 |
| L0 open-shard cache | Open search-engine handles | Per-process memory; repopulated after restart |
| Staging | Work in progress before sealing and publication | Builder disk with enough temporary capacity |

An `index_version_id` identifies a logical indexed corpus. An `artifact_id`
identifies the content of one physical realization, including its search engines.
An engine upgrade can produce another artifact without changing the logical
version or a session's version pin. An artifact hash grants no access: operations
still authenticate a tenant and name its logical version.

The binding slots are `staged`, `shadow` and `serving`. A verified candidate can
be bound to `staged` or `shadow`; only promotion changes `serving`. A collection's
active logical version and its retrieval engine selector are separate decisions.

## 2. Choose the process mode and scope selectors

| `MUNARIUM_RETRIEVAL_MODE` | User retrieval | Purpose |
|---|---|---|
| `postgres` | PostgreSQL | Baseline and ordinary deployment default |
| `mirror` | PostgreSQL | Build artifacts alongside the reference index without serving them |
| `shadow` | PostgreSQL | Sample candidate Datastore retrieval for comparison |
| `datastore` | Per collection/legacy-shape rollout selector | Serve selected scopes from verified artifacts; unselected scopes remain on PostgreSQL |

Use `mirror` to prepare an existing corpus, optionally measure `shadow`, then
start the process in `datastore` mode with selectors still set to `postgres`.
Prewarm and promote candidates before selecting Datastore for each scope.
Changing the environment variable alone does not move every collection.

Modes other than `postgres` require the PostgreSQL catalog and a local root.
Other missing capabilities can cause mirror/shadow to degrade to PostgreSQL;
Datastore serving refuses startup when it cannot support the requested mode.
An unknown mode logs a warning and falls back to PostgreSQL. Inspect the effective
mode and capabilities in `/admin/storage`, rather than accepting a healthy process
as proof that Datastore is enabled.

After a scope is selected for Datastore, a missing/unusable serving artifact
causes a refusal, not a silent query against PostgreSQL. `/readyz` reflects the
replica's ability to serve its required scopes; `/healthz` only shows liveness.

In `datastore` mode, a replica waits for a successful selection check before it
reports ready. An empty selection passes. Otherwise the replica must first open
the required serving artifacts. Staged prewarming can continue in the background.

## 3. Complete environment reference

The following tables list all 22 `MUNARIUM_DATASTORE_*` variables read by the
current code, plus the associated retrieval, identity and lifetime settings.
Defaults apply to this implementation. Configure numeric values explicitly as
plain integers in the documented units: several parsers fall back to defaults
on malformed input. Environment changes require container recreation.

### Storage and engine selection

| Variable | Default | Meaning and constraints |
|---|---|---|
| `MUNARIUM_RETRIEVAL_MODE` | `postgres` | `postgres`, `mirror`, `shadow` or `datastore`; see mode table |
| `MUNARIUM_DATASTORE_LOCAL_ROOT` | Unset | Writable local base directory, required outside PostgreSQL mode, for one Server process only. L1 is stored beneath `<root>/l1` |
| `MUNARIUM_DATASTORE_ARTIFACT_STORE` | Unset in capability detection | Set explicitly to `file`, `az`, `s3` or `gcs`. The factory defaults an omitted value to `file`, but capability detection treats omission as unavailable. `pg` is not implemented by the artifact factory |
| `MUNARIUM_DATASTORE_ARTIFACT_CONTAINER` | `indexes` | Separate artifact container/bucket for cloud storage; provision it and grant access |
| `MUNARIUM_DATASTORE_ARTIFACT_PREFIX` | `v1` | Object-key prefix for published artifacts; keep consistent across readers and builders |
| `MUNARIUM_DATASTORE_ARTIFACT_ROOT` | `<LOCAL_ROOT>/l2` | Durable directory for the `file` artifact store; explicit value allows a separate volume |
| `MUNARIUM_DATASTORE_STAGING_ROOT` | `<LOCAL_ROOT>/staging` | Build workspace; explicit value allows separate temporary storage. Only a process that builds needs it |
| `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` | `500000` | A direct build or a copy of a PostgreSQL index (backfill, rebuild) with vectors selects DiskANN when the **version** has at least this many passages and `vector-diskann` is compiled in; below it the vectors are exact. A version that is divided into parts is counted whole, also where one part holds few passages. A part that is kept from an earlier version keeps its vector index. `off` forces exact vectors; numeric values are clamped to at least 1; malformed values warn and select exact. Does not change already sealed artifacts. A version that already has an exact copy keeps it. See [exact or approximate vectors](#exact-or-approximate-vectors) |
| `MUNARIUM_DATASTORE_VECTOR_SEARCH_LIST` | `200` | Search list that a new DiskANN index records: how many candidates a search keeps while it walks the graph. A longer list finds more and costs processor time. A value that is not a positive number warns and keeps 200. An artifact keeps the list that it was built with, 100 for one built before 1.7.0. A search of a file-backed artifact walks at least twice the candidates that it asks for, so a shorter list changes nothing there. It asks for the runbook's `session.candidate_n`, 50 by default, which makes that floor 100. Neither length goes beyond the number of passages of the part. A filtered search sizes its list from the share of permitted passages, and compares them all where they are few |
| `MUNARIUM_DATASTORE_PART_PASSAGES` | `500000` | Largest number of passages in one part of an [index in parts](#indexes-in-parts). `off` gives every new version one complete artifact. A value that is neither a positive number nor `off` makes the build fail |

The `file` artifact store is a useful single-machine choice. Keep L2 separate
from `<LOCAL_ROOT>/l1`; do not point durable artifacts at an eviction directory.
Separate sibling directories on a persistent volume are sufficient for the local
walkthrough. Keep enough free space for L2, L1 and staging together.

Put `<LOCAL_ROOT>` on a volume that outlives the container if indexes are large.
After a restart, Server then uses the artifacts in L1 again instead of fetching
all of them from L2. It compares every byte of an artifact with its manifest
before the first use. One that was changed or cannot be read is removed and
fetched again, and the log says how many there were. Artifacts that no search
or readiness check asked for are removed when an hour has passed without a
request for any of them.

[Search Servers](../ops/search-servers.md) can hold the indexes for the Servers
that answer requests. Those then need no `<LOCAL_ROOT>` to search.

Each Server process needs its own `<LOCAL_ROOT>`. A second process on the same
directory does not start in Datastore mode, and its message names the directory.
In shadow mode it starts without comparisons. Therefore stop a container on a
persistent volume before you start its successor. In Kubernetes, give each
replica its own volume with a StatefulSet, or keep `emptyDir`. Releases before
this one do not hold the directory, so stop them yourself before an update. The
file system of `<LOCAL_ROOT>` must support file locks. Replicas can share the
artifact store and its directory `MUNARIUM_DATASTORE_ARTIFACT_ROOT`, which this
rule does not concern.

Cloud artifacts reuse the source-store configuration's account/region/endpoint
and credential mechanism, replacing its container/bucket with the artifact
container. Use matching cloud selectors, such as `MUNARIUM_SOURCE_STORE=s3` and
`MUNARIUM_DATASTORE_ARTIFACT_STORE=s3`. The factory derives the actual cloud client
from the **source-store configuration**; the artifact selector is not an
independent cloud credential configuration. A `pg`, `mem` or `file` source store
cannot supply that cloud client. There is no separate artifact account or
artifact-key environment variable. A source-container-scoped SAS may not permit
access to the artifact container; provision credentials covering the intended
operations on both without putting tokens in recorded URLs.

Use the [source-store configuration guide](source-stores.md) for all Azure, S3
and GCS endpoint/credential options and [Managing keys and secrets](managing-key-and-secrets.md#9-other-backend-secrets)
for secret references and rotation. Selecting `MUNARIUM_SOURCE_STORE=pg` remains
supported for **raw documents**, independently of the artifact backend restriction.

### Linux artifact and scratch permissions

The standalone Datastore reader can open sealed artifacts on a read-only
filesystem. Its Tantivy adapter still materializes the verified lexical archive
into a temporary directory and keeps that directory for the open shard's mmap
lifetime. Configure `TMPDIR` **before starting the Linux process** to an existing,
separate writable directory. Both build/seal and open need scratch space;
`MUNARIUM_DATASTORE_STAGING_ROOT` does not select Tantivy's temporary directory.

The serving identity needs read access to artifact files, read/search access to
artifact directories, and search (`x`) permission on every ancestor. Scratch
needs read/write/search permission for that identity and sufficient space for
each simultaneously open lexical index. A private mount owned by the process
UID with mode `0700` is sufficient; do not make a host directory broadly writable.
Keep scratch mounted and available until all readers have closed. Normal shard
drop removes its own temporary directory; it does not remove neighboring files.
Process death does not promise temporary-directory cleanup, so use disposable
per-instance storage or separately managed cleanup after readers have stopped.

Run `./tools/test-datastore-permissions.ps1` from `server/` with Docker Desktop
in Linux-container mode (or a Linux Docker engine). The runner builds the existing
round-trip corpus before serving, then runs as UID/GID `65532` with no capabilities,
no network, a read-only image filesystem including artifacts, and a private
64 MiB `/scratch` tmpfs. It checks lexical/vector queries across close/reopen,
scratch lifetime and owned cleanup, missing/read-only scratch, denied ancestor
traversal, and corrupt manifests. Each serving process has a 60-second timeout.
Only allowlisted public source files enter its build context; host directories
are not mounted into the serving containers. Containers and the uniquely tagged
test image are removed; Docker build caches and the ignored local receipt remain.

This qualifies the standalone reader's default Tantivy/flat-vector configuration.
"Standalone" here means the datastore's own round-trip fixture, which runs with no
Server or database but is built inside the Server workspace. Qualification as a
separately resolved embedded library, in four feature sets, is recorded in
[embedded-support.md](../embedded-support.md); this permission record remains
specific to Linux and the default configuration.
Server's hydration cache, catalog and builder have additional writable paths
described above; the fixture does not qualify a read-only Server local root or
DiskANN. No new constructor or Server configuration is needed for `TMPDIR`.
Windows AppContainer is a separate, unadopted tier (`not_requested` in this
profile); neither ordinary Windows execution nor this Linux fixture qualifies
its token, ACL or ancestor-handle conditions. If Linux Docker is unavailable,
the dependent checks are `not_run`, never inferred passes.

### Cache capacity, pins and retention

| Variable | Default | Meaning and constraints |
|---|---|---|
| `MUNARIUM_DATASTORE_L1_HIGH_WATERMARK` | `8589934592` (8 GiB) | L1 byte budget that triggers eviction; not a total-volume budget |
| `MUNARIUM_DATASTORE_L1_LOW_WATERMARK` | `6442450944` (6 GiB) | Target after eviction; must be strictly below the high watermark |
| `MUNARIUM_DATASTORE_L0_OPEN_SHARDS` | `1000` | Maximum cached open indexes. An index in parts counts once, and versions that share a part open it once. Each artifact maps about ten files, and Linux lets a process map 65,530 |
| `MUNARIUM_DATASTORE_L0_BYTES` | One quarter of `MUNARIUM_REQUEST_MEMORY_BYTES`, at least 256 MiB | Memory for the open indexes, see [memory of open indexes](#memory-of-open-indexes). The index used longest ago is closed first. One index that is larger alone stays open |
| `MUNARIUM_DATASTORE_PIN_HORIZON` | Derived | Seconds a deactivated version remains serving-required; the derived minimum is `max(session_idle_ttl_secs, 1) + 21600` today |
| `MUNARIUM_DATASTORE_ALLOW_SHORT_PIN_HORIZON` | `false` | Only case-insensitive `true` bypasses the minimum-horizon check; accepts the possibility that a supported session outlives artifact retention |
| `MUNARIUM_DATASTORE_RETIRED_RETENTION` | Twice the **derived** horizon | Seconds that a version which is not in use stays searchable before its [files are given up](#removal-of-unused-index-files); validation requires it to be at least the configured pin horizon. Raising an explicit horizon does not automatically raise this default |
| `MUNARIUM_DATASTORE_REMOVALS` | One per processor | Unused artifacts whose files one Server removes at the same time |

There is no separately configurable runbook TTL or recovery-margin variable in
this code; the derivation uses the session TTL for both lifetimes and adds six
hours. `MUNARIUM_SESSION_IDLE_TTL_SECS=0` means sessions do not expire, so no
finite horizon fully covers them. Startup warns when that value is combined
with an omitted horizon. Choose a finite session policy for the tutorial and
review the effect on existing sessions before changing it on a live deployment.

The required set includes active versions and versions within the horizon from
**deactivation**, not from original build time. Never manually remove L2 bytes
while a supported pin may need them. Retention settings do not constitute a
complete object-store lifecycle policy or authorize deleting catalog rows.

### Building, reconciliation and readiness

| Variable | Default | Meaning and constraints |
|---|---|---|
| `MUNARIUM_DATASTORE_BUILDER` | Off | Case-insensitive `enabled` starts the durable build-job worker; it requires PostgreSQL. Does not enqueue work or select a serving engine. On a stop signal the worker claims nothing more and a build in flight finishes or releases its claim at its next safe boundary within `MUNARIUM_SHUTDOWN_GRACE_SECS` (SCALE-2; see [cluster operation](../ops/clustering.md#how-to-run-it)) |
| `MUNARIUM_DATASTORE_BUILDER_POLL_MS` | `5000` | Queue polling milliseconds, clamped to at least 250 |
| `MUNARIUM_DATASTORE_JOB_LEASE_SECS` | `600` | Claimed-job lease seconds, clamped to at least 30; the worker renews it during execution. Each claim has a generation (the job's `attempts` after that claim), and renewal and completion require it, so a superseded claim cannot write, even from a replica restarted under the same instance name. A lapsed lease is re-offered until the job has been claimed three times. On each poll, the builder moves jobs whose final claim lapsed to `failed` and releases their target for a new request. Publication is fenced by the same generation; see [durable jobs](#5-backfill-and-verify-existing-indexes) |
| `MUNARIUM_DATASTORE_JOB_SCHEDULING` | `fifo` | How a builder picks its next job (ClearView R8). `fifo` is the v1.4 global queue, oldest job first across tenants. `tenant_fair` gives every tenant with eligible work an equal claim turn and starts that tenant's oldest eligible job; see [fair claiming](#fair-claiming-across-tenants). Any other value stops the builder from starting. Set the same value on every builder |
| `MUNARIUM_DATASTORE_JOB_EVENTS_PER_TENANT` | stored value (provisional `1024`) | Build-job events retained per tenant (ClearView B2). A builder writes it to the database at startup, so it applies to every writer; set the same value everywhere. A value that is not a positive integer stops the builder from starting. Provisional and unmeasured; see [progress and event history](#progress-and-event-history) |
| `MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS` | `60` | Interrupted sealed-build reconciliation interval, clamped to at least 30 seconds; also runs at startup |
| `MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS` | `15000` | Serving warmer/selector refresh interval, clamped to at least 1000 milliseconds |
| `MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS` | `120000` | Startup hydration deadline used by the readiness warmer; does not permit serving incomplete scopes after expiry |

#### PostgreSQL direct-build preparation

Set `MUNARIUM_DATASTORE_DIRECT_SPOOL=enabled` on builders to spill prepared
chunks from queued direct jobs to disk before committing PostgreSQL rows.
The default `off` uses serial in-memory preparation. These settings affect
execution only. Jobs with identical inputs and outcomes retain their logical
version ID, chunk order, vectors, and provenance. Activation still requires
the ordinary operator action. Invalid enabled-spool settings prevent the
builder from starting.

| Variable | Default when enabled | Limit |
|---|---|---|
| `MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES` | One per processor, as far as each gets 128 MiB of the preparation bytes. At least 2 where they fit | Source slots per attempt, from 1 to 32. Completed extractions keep their slot until the builder writes them in source order |
| `MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES` | One quarter of the request memory, at most 1 GiB. At least 256 MiB, or half of the request memory if that is less | Byte budget per attempt, divided evenly across source slots. Each slot reserves half for the source and its extraction copy, and half for retained extracted text and metadata. Spool frames and encoded chunk batches are capped at one slot. Allow at least 4096 bytes per slot and at most 1 GiB total |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES` | One quarter of the free staging disk, at least 8 GiB where that fits. Half of the free disk if less than 8 GiB is free | Maximum spool bytes per attempt, including record framing. Must be positive |

A value that you set is used as it is. If you set only the preparation bytes,
Server prepares 2 sources at once, as in earlier releases, so that the largest
document that fits does not change. The free disk is read when an attempt
starts, without the space that running attempts still need. `GET /v1/limits`
shows the present values and where they come from: `default`, `request_memory`,
`processors`, `free_disk` or `environment`.

**Size the process first.** A builder loop runs one job at a time. Before
claiming a spooled direct job, it reserves the entire preparation budget
from the [process pool](../ops/admission.md#memory-for-large-requests-and-replies).
All such attempts together can use at most half the pool, rounded down.
Server refuses startup if one attempt cannot fit. If other work holds the
bytes, the job waits without consuming a claim or a tenant scheduling turn.
Another replica can still take it. The next waiting build has priority over
new large requests for its share as earlier buffers are released.

For example, on a builder with 8 GiB of memory, if the rest of the process
and operating system fit in 6 GiB, allocate 2 GiB to the pool. The following
settings allow eight sources, each with the same 128 MiB slot as the default
pair. A source can occupy 32 MiB plus its extraction copy. The other 64 MiB
covers retained text and metadata. Allow extra memory outside the pool for
the source inventory, database buffers, overlapping frames and sealing.
[Isolated PDF extraction](document-intelligence.md#isolated-pdf-extraction)
and cache access draw from the same process pool as preparation, with
separate reservations. Upgraded databases keep two workers with a 512 MiB
address space limit each until adoption. Fresh or adopted deployments
default to one worker per available CPU, up to 16 and subject to memory.
With no explicit worker limits the 2 GiB pool in this example selects
the smaller 512 MiB child limit at startup. The larger defaults need
2,816 MiB plus 8 KiB for one full PDF including its input and buffers.
Allow room for both preparation and extraction when sizing the pool.
The ordinary seal collects all chunks.
Measure peak memory with your own extractors and documents before rollout.

```sh
MUNARIUM_DATASTORE_BUILDER=enabled
MUNARIUM_DATASTORE_DIRECT_SPOOL=enabled
MUNARIUM_REQUEST_MEMORY_BYTES=2147483648
MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES=8
MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES=1073741824
MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES=68719476736
MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES=17179869184
# Bounded sealing writes exact vectors only, also for a large version.
MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD=off
```

This example needs at least 80 GiB free before extraction (64 GiB for
the spool and 16 GiB for the bounded seal), plus headroom for other writes.
On Linux and Windows the builder checks caller-available space under the
spool root lock. For each live attempt sharing that root it adds the unwritten
spool allowance and the full seal allowance, since seal files can be replaced.
On a shared volume, drain older builders before upgrading. A live spool with
no quota record prevents admission until its owner finishes. An unlocked
leftover has no future writes and its existing bytes already reduce free space.

A shortfall fails the job with [`staging_space`](../api/errors.md#job-failure-staging_space)
before the first source read or document intelligence call. The log gives
the required and available bytes. Free space can still change after this
check. If the reading fails, the builder warns once per process and continues.
A later write failure still reports `storage_error`. See the
[build counters](../observability.md#direct-build-capacity) on each replica.

Use protected, non-serving staging storage that supports exclusive file locks.
The builder creates a private `direct-spool-v1` directory under
`MUNARIUM_DATASTORE_STAGING_ROOT`. On Linux the directory uses mode `0700`.
On Windows development machines, restrict the staging ACL to the builder
identity. Each attempt holds an exclusive file lock until it finishes.
Enabled builders reclaim only unlocked attempt spools on startup. On failure
or cancellation, the builder drops its own spool. Size the volume for all
concurrent attempts plus the ordinary artifact build workspace.

The builder checks fetched bytes against the source snapshot before extraction
and checks for source replacement again before committing the prepared rows.
If a source changes, retry the build to take a new snapshot. Source and spool
limit errors, including disk exhaustion, fail the job with `storage_error`.
The logical version stays inactive on commit and its writes require the
current claim. The byte budget governs preparation buffers. Extractor working
memory follows the selected extraction profile.

#### Bounded Datastore direct-build sealing

On builders with `MUNARIUM_DATASTORE_DIRECT_SPOOL=enabled`, set
`MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES` to a positive byte count to stream exact
direct builds from the spool into file-backed artifact staging. Leave the
setting unset to use the existing seal. Logical version IDs, record order,
flat-vector bytes and provenance follow the same build inputs in both modes.
Tantivy assigns fresh segment IDs on cold builds. The bounded path writes
separate lexical segments, so newly built artifacts can have different hashes.

Size the volume for both the PostgreSQL preparation spool and the seal budget
for each concurrent attempt. The seal budget includes the temporary vector
tail and the overlap between the Tantivy directory and its archive. The writer
checks Tantivy's output after each bounded indexing batch. It admits up to
4 MiB per serialized record and caps the in-memory chunk-ID and source-ID
tables. The source inventory and extraction outcomes remain in memory for the
canonical build specification. A quota or disk failure reports `storage_error`.
Staging mounts without hard links need room to copy one component while its
scratch file is still present.

If the builder's vector policy selects DiskANN for a job, bounded sealing
returns `invalid_input` before claiming an artifact attempt. Retrying the job
will keep returning this error until the builder configuration changes. Set
`MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD=off` to use bounded sealing for all
direct jobs on a builder. Unset `MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES` on builders
that should use the ordinary seal with DiskANN.

The builder streams and verifies components before publishing the manifest.
Cancellation before publication intent removes that attempt's scratch and
publishes no artifact. The earlier PostgreSQL commit can still leave an
inactive logical version. At startup and on each reconciliation interval the
builder scans its deployment's staging root, including when no attempts reached
seal. A builder can expire its own pre-seal attempt after the lease expires and
the staging lock is free. On a shared staging volume, any builder can reclaim an
unlocked stage whose owning attempt is terminal in PostgreSQL. Keep each
deployment's staging root separate.

The reconciler handles interrupted build publication; it is not a general
database-to-cache synchronization or backup service. For a queued build it
finishes only the manifest that build's claim recorded, and binds the artifact
only while that claim is still current. Synchronous rebuild/backfill
API calls do not require the queued-job worker, but they still require the
artifact and staging configuration.

### Shadow comparison

| Variable | Default | Meaning and constraints |
|---|---|---|
| `MUNARIUM_DATASTORE_SHADOW_SAMPLE_RATE` | `0` | One in N eligible turns sampled; 0 disables comparisons, 1 samples every eligible turn |
| `MUNARIUM_DATASTORE_SHADOW_MAX_CONCURRENT` | `2` | Maximum concurrent shadow comparisons; choose a positive capacity |
| `MUNARIUM_DATASTORE_QUERY_TIMEOUT_MS` | `5000` | Shadow candidate-query deadline, clamped to at least 1 millisecond; not a global timeout for all Datastore serving requests |

Shadow comparisons require `shadow` mode, usable artifacts and configured sampling.
Inspect the shadow counters in `/admin/storage`: completed comparisons, skipped
work, timeouts and dropped work matter when assessing coverage. Merely selecting
shadow mode with a zero sample rate produces no comparison evidence.

### Related Server settings

| Variable | Default | Datastore relevance |
|---|---|---|
| `MUNARIUM_STORE` | `memory` | Set `postgres` for catalog, bindings, jobs and rollout decisions |
| `MUNARIUM_DATABASE_URL` | Unset | Required PostgreSQL connection URI; keep credentials private |
| `MUNARIUM_SOURCE_STORE` | `az` with PostgreSQL; otherwise `mem` | Original document location and, for cloud artifacts, the client/credential source |
| `MUNARIUM_SESSION_IDLE_TTL_SECS` | `0` | Session expiry seconds; feeds the pin-horizon derivation |
| `MUNARIUM_INSTANCE_ID` | `HOSTNAME`, then `COMPUTERNAME`, then random fallback | Unique identity for each live replica/worker; do not share one across replicas |
| `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` | `local` | Environment scope of fleet snapshots/expectations; isolate independent deployments |
| `MUNARIUM_DEPLOYMENT_PLANE` | `rest` | Plane label in serving-node snapshots, matched by fleet expectations |
| `MUNARIUM_DEPLOYMENT_REVISION` | `local` | Revision label in serving-node snapshots; use the deployment's actual revision |

For connection pooling, authentication, TLS and other general Server options, use
the full [Server environment reference](../../README.md#configuration-env-vars).
Artifact envelope formats and compiled lexical/vector engines are binary
capabilities, not additional environment switches. Inspect the deployed image's
capabilities before promoting an artifact built by a different binary.

## 3A. Configure on-premises and cloud deployments

These profiles show concrete values for every setting in the reference above.
They are starting examples, not measured capacity recommendations. Choose one
profile, substitute your infrastructure and secret references, and retain the
build/verify/promote/rollout sequence below. Both start in `mirror` mode so that
installing the configuration does not immediately move user queries to Datastore.

### On-premises: Docker Compose with local durable artifacts

For a single Linux host or Docker Desktop in Linux container mode, merge this
service fragment into your existing Compose file. Preserve its authentication,
ports and database dependency configuration. `MUNARIUM_DATABASE_URL` below is a
private **host** environment variable or Compose interpolation value containing
the full connection URI. The service mapping explicitly passes it to the Server;
a host `.env` file alone would not do that. See
[Compose environment configuration](https://docs.docker.com/compose/how-tos/environment-variables/set-environment-variables/).

```yaml
services:
  server:
    image: iokaio/munarium:1.0.0
    environment:
      MUNARIUM_STORE: postgres
      MUNARIUM_DATABASE_URL: ${MUNARIUM_DATABASE_URL:?Supply the private database URI}
      MUNARIUM_SOURCE_STORE: pg
      MUNARIUM_RETRIEVAL_MODE: mirror
      MUNARIUM_DATASTORE_LOCAL_ROOT: /datastore/cache
      MUNARIUM_DATASTORE_ARTIFACT_STORE: file
      MUNARIUM_DATASTORE_ARTIFACT_ROOT: /datastore/artifacts
      MUNARIUM_DATASTORE_ARTIFACT_PREFIX: corpora/v1
      # Only used by cloud artifact backends; harmless but unused with file.
      MUNARIUM_DATASTORE_ARTIFACT_CONTAINER: indexes
      MUNARIUM_DATASTORE_STAGING_ROOT: /datastore/staging
      MUNARIUM_DATASTORE_L1_HIGH_WATERMARK: "8589934592"
      MUNARIUM_DATASTORE_L1_LOW_WATERMARK: "6442450944"
      MUNARIUM_DATASTORE_L0_BYTES: "1073741824"
      MUNARIUM_SESSION_IDLE_TTL_SECS: "3600"
      MUNARIUM_DATASTORE_PIN_HORIZON: "43200"
      MUNARIUM_DATASTORE_ALLOW_SHORT_PIN_HORIZON: "false"
      MUNARIUM_DATASTORE_RETIRED_RETENTION: "86400"
      MUNARIUM_DATASTORE_BUILDER: enabled
      MUNARIUM_DATASTORE_BUILDER_POLL_MS: "5000"
      MUNARIUM_DATASTORE_JOB_LEASE_SECS: "600"
      MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS: "60"
      MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS: "15000"
      MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS: "120000"
      # Armed for a later change to shadow mode; inactive in mirror mode.
      MUNARIUM_DATASTORE_SHADOW_SAMPLE_RATE: "10"
      MUNARIUM_DATASTORE_SHADOW_MAX_CONCURRENT: "2"
      MUNARIUM_DATASTORE_QUERY_TIMEOUT_MS: "5000"
      MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD: "off"
      MUNARIUM_INSTANCE_ID: onprem-server-01
      MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID: onprem-lab
      MUNARIUM_DEPLOYMENT_PLANE: rest
      MUNARIUM_DEPLOYMENT_REVISION: datastore-r1
    volumes:
      - datastore-local:/datastore
volumes:
  datastore-local:
```

Use a fresh volume or explicitly prepare ownership for UID 65532. Adapt the
section 4 initialization helper to mount `datastore-local` at `/datastore`;
initialize before starting the Server. L1 will be `/datastore/cache/l1`, with
durable L2 at `/datastore/artifacts` and build workspace at `/datastore/staging`.
Back up the artifact directory. Reserve disk beyond the 8 GiB L1 watermark for
all durable artifacts and concurrent staging work.

This profile permits one-hour idle sessions, a twelve-hour pin horizon and
twenty-four-hour retention. The horizon exceeds the seven-hour derived minimum;
retention exceeds the explicitly configured horizon. Exact vectors provide a
baseline for later approximate-search comparison. The 1-in-10 sample rate only
takes effect after changing `MUNARIUM_RETRIEVAL_MODE` to `shadow` and recreating
the Server. Later use `datastore` mode for prewarming and selected-scope serving.
Keep `ALLOW_SHORT_PIN_HORIZON=false` for normal deployments in both environments.

Give another host a different `MUNARIUM_INSTANCE_ID`. This local-volume example
does not distribute L2 to another machine; for multiple on-premises hosts, use
shared object storage such as a provisioned S3-compatible service. Replace the
storage-related environment entries with this overlay, and mount the private
key file at the indicated container path:

```yaml
MUNARIUM_SOURCE_STORE: s3
MUNARIUM_S3_BUCKET: munarium-sources
MUNARIUM_S3_REGION: us-east-1
MUNARIUM_S3_ENDPOINT: https://minio.example.internal:9000
MUNARIUM_S3_FORCE_PATH_STYLE: "true"
MUNARIUM_S3_ACCESS_KEY_ID: munarium-lab-writer
MUNARIUM_S3_SECRET_KEY_REF: file:/run/secrets/s3-key
MUNARIUM_DATASTORE_ARTIFACT_STORE: s3
MUNARIUM_DATASTORE_ARTIFACT_CONTAINER: munarium-indexes
MUNARIUM_DATASTORE_ARTIFACT_PREFIX: onprem-lab/v1
```

Use the access-key ID actually issued by your object store. Provision both
buckets, ensure the HTTPS certificate is trusted by the container, and grant
the identity the required source/artifact operations. Remove
`MUNARIUM_DATASTORE_ARTIFACT_ROOT` with this overlay: L2 is now the artifact bucket.
Retain local cache and staging directories. On Compose, declare an `s3-key`
file-backed secret and grant it to `server`, as shown in
[Managing keys and secrets](managing-key-and-secrets.md#4-mount-an-ai-key-and-apply-its-provider-configuration).

### Cloud: Kubernetes configuration with S3 artifacts

The following ConfigMap is a concrete cloud profile. The bucket names are
placeholders you must replace with provisioned names. An already configured
workload identity supplies access through the ambient AWS credential chain;
neither the ConfigMap nor the service-account name grants those permissions.
Use matching S3 source and artifact stores, with distinct buckets and a shared
region. The cluster must also reach the external PostgreSQL service.

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: munarium-datastore
data:
  MUNARIUM_STORE: postgres
  MUNARIUM_SOURCE_STORE: s3
  MUNARIUM_S3_BUCKET: example-munarium-sources
  MUNARIUM_S3_REGION: us-east-1
  MUNARIUM_RETRIEVAL_MODE: mirror
  MUNARIUM_DATASTORE_LOCAL_ROOT: /datastore/cache
  MUNARIUM_DATASTORE_ARTIFACT_STORE: s3
  MUNARIUM_DATASTORE_ARTIFACT_CONTAINER: example-munarium-indexes
  MUNARIUM_DATASTORE_ARTIFACT_PREFIX: production/v1
  # ARTIFACT_ROOT is intentionally absent: only the file backend uses it.
  MUNARIUM_DATASTORE_STAGING_ROOT: /datastore/staging
  MUNARIUM_DATASTORE_L1_HIGH_WATERMARK: "34359738368"
  MUNARIUM_DATASTORE_L1_LOW_WATERMARK: "25769803776"
  MUNARIUM_DATASTORE_L0_BYTES: "4294967296"
  MUNARIUM_SESSION_IDLE_TTL_SECS: "28800"
  MUNARIUM_DATASTORE_PIN_HORIZON: "86400"
  MUNARIUM_DATASTORE_ALLOW_SHORT_PIN_HORIZON: "false"
  MUNARIUM_DATASTORE_RETIRED_RETENTION: "172800"
  MUNARIUM_DATASTORE_BUILDER: enabled
  MUNARIUM_DATASTORE_BUILDER_POLL_MS: "2000"
  MUNARIUM_DATASTORE_JOB_LEASE_SECS: "1200"
  MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS: "60"
  MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS: "5000"
  MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS: "300000"
  MUNARIUM_DATASTORE_SHADOW_SAMPLE_RATE: "100"
  MUNARIUM_DATASTORE_SHADOW_MAX_CONCURRENT: "4"
  MUNARIUM_DATASTORE_QUERY_TIMEOUT_MS: "10000"
  MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID: production-us-east-1
  MUNARIUM_DEPLOYMENT_PLANE: rest
  MUNARIUM_DEPLOYMENT_REVISION: datastore-r1
```

The cloud values allow a 32 GiB L1 cache with a 24 GiB eviction target, eight-hour
idle sessions, a twenty-four-hour horizon and forty-eight-hour retention. The
derived minimum is fourteen hours, so both lifetime constraints hold. The
five-minute hydration deadline accommodates a larger cold cache; size it from
measured downloads rather than treating a larger deadline as a repair for failed
storage access. A version of 500,000 passages or more gets approximate
vectors, unless you set another threshold; check what they find with your own
questions before you promote such an artifact
([exact or approximate vectors](#exact-or-approximate-vectors)). Shadow mode samples 1 in 100
eligible turns, up to four concurrent comparisons with a ten-second deadline.

Inject this ConfigMap and private credentials into the Server container using
`envFrom` and `secretKeyRef`. Obtain a unique replica identity from the Pod name.
This is a **Deployment Pod-template fragment** to merge into an existing workload,
not a complete Deployment or an instruction to expose the service publicly:

```yaml
spec:
  template:
    spec:
      serviceAccountName: munarium-storage
      securityContext:
        runAsUser: 65532
        runAsGroup: 65532
        fsGroup: 65532
      containers:
        - name: server
          image: iokaio/munarium:1.0.0
          envFrom:
            - configMapRef:
                name: munarium-datastore
          env:
            - name: MUNARIUM_DATABASE_URL
              valueFrom:
                secretKeyRef:
                  name: munarium-runtime
                  key: database-url
            - name: MUNARIUM_AUTH_MODE
              value: static
            - name: MUNARIUM_STATIC_TOKENS
              valueFrom:
                secretKeyRef:
                  name: munarium-runtime
                  key: static-tokens
            - name: MUNARIUM_TOKEN_SECRET
              valueFrom:
                secretKeyRef:
                  name: munarium-runtime
                  key: token-secret
            - name: MUNARIUM_INSTANCE_ID
              valueFrom:
                fieldRef:
                  fieldPath: metadata.name
          volumeMounts:
            - name: datastore-cache
              mountPath: /datastore/cache
            - name: datastore-staging
              mountPath: /datastore/staging
      volumes:
        - name: datastore-cache
          emptyDir:
            sizeLimit: 48Gi
        - name: datastore-staging
          emptyDir:
            sizeLimit: 64Gi
```

Create `munarium-runtime` through your private secret-delivery process, in the
same namespace; its `database-url` value is a complete URI with the intended TLS
configuration, not a file path. Choose a workload identity supported by the cloud
credential chain or explicitly inject the S3 key pair through the supported
reference mechanism. Follow the Kubernetes documentation for
[environment injection](https://kubernetes.io/docs/tasks/inject-data-application/define-environment-variable-container/),
[Secret references](https://kubernetes.io/docs/tasks/inject-data-application/distribute-credentials-secure/) and
[Pod identity fields](https://kubernetes.io/docs/tasks/inject-data-application/environment-variable-expose-pod-information/).

The cache and staging volumes are disk-backed temporary storage. They are lost
when the Pod is removed; durable L2 remains in S3. Set node capacity and the
workload's ephemeral-storage requests/limits to cover both volumes plus logs and
container overhead: `sizeLimit` is not a reservation. Use suitable persistent
per-replica storage instead if repeated cold hydration is unacceptable. Retain
the deployment's readiness probes, resource limits, TLS/ingress and identity
configuration when merging this fragment.

For dedicated reader and builder deployments, omit `MUNARIUM_DATASTORE_BUILDER`
from the readers or override it to `disabled`; retain `enabled` on the builders.
Keep their database, environment ID and L2 namespace aligned. Do not put one
fixed instance ID into the shared ConfigMap. Set the actual plane/revision labels
per deployment and update fleet expectations before promotion. After ConfigMap
or environment-secret updates, roll out replacement Pods; running processes do
not automatically receive new environment values.

### Azure Blob and GCS alternatives

Keep the cloud profile's cache, lifetime, worker, readiness and shadow settings.
Replace **all** S3-specific entries and the source/artifact selectors with one of
the following maps; also replace the workload's credential delivery accordingly.

For Azure Blob on a platform exposing the managed-identity endpoint supported by
the Server (for example an appropriately configured Azure VM or Container Apps
deployment), the environment map is:

```yaml
MUNARIUM_SOURCE_STORE: az
MUNARIUM_AZURE_STORAGE_ACCOUNT: examplestorageaccount
MUNARIUM_AZURE_BLOB_CONTAINER: sources
MUNARIUM_BLOB_AUTH: managed_identity
MUNARIUM_DATASTORE_ARTIFACT_STORE: az
MUNARIUM_DATASTORE_ARTIFACT_CONTAINER: indexes
MUNARIUM_DATASTORE_ARTIFACT_PREFIX: production/v1
```

Provision both containers and assign the identity the necessary data-plane
access. For a user-assigned identity, also set `MUNARIUM_AZURE_CLIENT_ID` to its
client ID. Do not assume an arbitrary Kubernetes service account becomes an
Azure managed identity. Where ambient identity is unavailable, change
`MUNARIUM_BLOB_AUTH` to `sas` and set `MUNARIUM_BLOB_SAS_REF` to a delivered secret
reference such as `file:/run/secrets/blob-sas`; its authorization must cover both
source and artifact containers. The local cache/staging paths still require
writable container mounts even when L2 is Azure Blob.

For GCS with a deliberately supplied service-account JSON file:

```yaml
MUNARIUM_SOURCE_STORE: gcs
MUNARIUM_GCS_BUCKET: example-munarium-sources
MUNARIUM_GCS_CREDENTIALS_REF: file:/run/secrets/gcs-service-account.json
MUNARIUM_DATASTORE_ARTIFACT_STORE: gcs
MUNARIUM_DATASTORE_ARTIFACT_CONTAINER: example-munarium-indexes
MUNARIUM_DATASTORE_ARTIFACT_PREFIX: production/v1
```

Deliver the JSON as a readable secret mount; do not place its contents in the
ConfigMap. If the deployment instead supplies a supported ambient credential
chain, omit `MUNARIUM_GCS_CREDENTIALS_REF` and validate that identity's access to
both buckets. In either cloud alternative, omit `MUNARIUM_DATASTORE_ARTIFACT_ROOT`
because there is no local-file L2 directory.

These cloud maps are configuration examples checked against the Server's input
contract. They do not provision storage, identities or PostgreSQL, and have not
been exercised against live cloud resources as part of this guide. Before rollout,
verify credential access, artifact publication and hydration from every intended
replica, then repeat the query, cold-restart and rollback checks below.

## 4. Add local artifact storage to the Docker deployment

Start with the two-document collection and working PostgreSQL retrieval from
[getting started](getting-started.md). Keep its Compose project, PostgreSQL
volume, credentials and ports. Merge this fragment into that `compose.yaml`;
it shows **additions and replacements**, not a standalone deployment:

```yaml
services:
  datastore-init:
    image: pgvector/pgvector:pg16
    user: "0:0"
    profiles: [tools]
    entrypoint: ["/bin/sh", "-c"]
    command: ["chown 65532:65532 /datastore"]
    volumes:
      - datastore-data:/datastore
  server:
    environment:
      MUNARIUM_RETRIEVAL_MODE: mirror
      MUNARIUM_DATASTORE_LOCAL_ROOT: /var/lib/munarium-datastore
      MUNARIUM_DATASTORE_ARTIFACT_STORE: file
      MUNARIUM_DATASTORE_ARTIFACT_ROOT: /var/lib/munarium-datastore/l2
      MUNARIUM_DATASTORE_STAGING_ROOT: /var/lib/munarium-datastore/staging
      MUNARIUM_DATASTORE_BUILDER: enabled
      MUNARIUM_SESSION_IDLE_TTL_SECS: "3600"
      MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID: local-datastore
      MUNARIUM_DEPLOYMENT_PLANE: rest
      MUNARIUM_DEPLOYMENT_REVISION: local-guide
    volumes:
      - datastore-data:/var/lib/munarium-datastore
volumes:
  datastore-data:
```

This example's finite session TTL derives a seven-hour pin horizon and a
fourteen-hour retention default. The helper only changes ownership of the newly
created volume's root. Run it before the nonroot Server needs to create its
subdirectories; adapt permissions deliberately when using an existing populated
volume or Windows bind mount. The Server image has no shell for such repairs.

```powershell
docker compose config --quiet
if ($LASTEXITCODE -ne 0) { throw 'Invalid Compose configuration' }
docker compose run --rm --no-deps datastore-init
if ($LASTEXITCODE -ne 0) { throw 'Datastore volume initialization failed' }
docker compose up -d --no-deps --force-recreate server
if ($LASTEXITCODE -ne 0) { throw 'Server recreation failed' }
```

Wait for `/readyz` to return 200 and inspect `/admin/storage` using a `mgmt`
credential for your tenant. Confirm configured and effective `mirror` mode, a
usable catalog, artifact store, writable cache and compiled engines. For the
following API calls use the **rw** token from the local tutorial. If you changed
that token or the host port, update the values first.

```powershell
$base = 'http://127.0.0.1:18080'
$headers = @{ Authorization='Bearer devtoken'; 'X-Munarium-Uid'='datastore-operator' }
function Get-DatastoreJson([string]$Path) {
    Invoke-RestMethod "$base$Path" -Headers $headers
}
function Send-DatastoreJson([string]$Method, [string]$Path, $Body) {
    Invoke-RestMethod "$base$Path" -Method $Method -Headers $headers `
        -ContentType application/json -Body ($Body | ConvertTo-Json -Depth 10)
}
$collections = Get-DatastoreJson '/v1/collections'
$collection = @($collections.collections | Where-Object name -eq 'starter-documents')
if ($collection.Count -ne 1 -or -not $collection[0].active_index) {
    throw 'Complete the getting-started corpus build and approval first'
}
$collectionId = $collection[0].id
$activeIndex = $collection[0].active_index
```

The `active_index` is a logical index version. Do not use a ledger `version_id`,
run ID, artifact hash or collection name in its place.

## 5. Backfill and verify existing indexes

For the small tutorial collection, synchronously backfill every serving-required
version. Existing PostgreSQL indexes stay active throughout this step:

```powershell
$backfill = Send-DatastoreJson Post '/v1/index-artifacts/backfill' @{collection_id=$collectionId}
$backfill.versions | Format-Table index_version_id, reason, outcome, error
if (-not $backfill.complete -or -not @($backfill.versions).Count) {
    throw 'Backfill incomplete; inspect per-version outcomes before continuing'
}
$requiredVersions = @($backfill.versions | Where-Object { $_.outcome -ne 'retention-unavailable' } | Select-Object -ExpandProperty index_version_id)
foreach ($indexId in $requiredVersions) {
    $verified = Send-DatastoreJson Post "/v1/index-artifacts/$indexId/verify" @{}
    if (-not @($verified.results).Count -or @($verified.results | Where-Object { -not $_.verified }).Count) {
        throw "Artifact verification failed for $indexId"
    }
    Get-DatastoreJson "/v1/index-artifacts/$indexId"
}
```

`published`, `converged` and `already_built` report successful artifact outcomes;
`deferred` means another node holds the build, so poll/retry and inspect final
state. An HTTP success alone does not mean every required version is complete.
A retired version marked `retention-unavailable` stays inaccessible and does
not need an artifact for rollout. The active version must be permitted and
have a verified serving artifact.
Builds may fill an empty `staged` slot, but an existing candidate is not silently
replaced. Status shows artifact states and slot generations; inspect them before
choosing the candidate to serve.

For large collections use durable jobs instead of holding a synchronous request
open. `MUNARIUM_DATASTORE_BUILDER=enabled` must be set on a PostgreSQL-connected
worker with access to staging and the same L2 storage. Enqueue, retain the job ID,
poll its state and inspect its result. In particular, a backfill job can execute
successfully while its result reports `complete: false`.

| Operation | API and input | CLI equivalent |
|---|---|---|
| Backfill required versions | `POST /v1/index-build-jobs`, `kind: backfill`, `collection_id` | `mmctl datastore jobs enqueue backfill <collection-id>` |
| Rebuild a logical version | Same route, `kind: rebuild`, `index_version_id` | `mmctl datastore jobs enqueue rebuild <index-version-id>` |
| Direct collection build | Same route, `kind: direct`, `collection_id`, optional `max_chars`, `watermark_seq` | `mmctl datastore jobs enqueue direct <collection-id> --max-chars N --watermark N` |
| Inspect/list jobs | `GET /v1/index-build-jobs/{job_id}` or `GET /v1/index-build-jobs` | `mmctl datastore jobs get <job-id>` or `list` |
| Cancel | `POST /v1/index-build-jobs/{job_id}/cancel` | `mmctl datastore jobs cancel <job-id>` |
| Per-version outcomes | `GET /v1/index-build-jobs/{job_id}/versions`, optional `cursor`, `limit` (1 to 200, default 50) | None yet; use the API |
| Progress | `GET /v1/index-build-jobs/{job_id}/progress` | None yet; use the API |
| Event history | `GET /v1/index-build-jobs/{job_id}/events`, optional `cursor`, `limit` | None yet; use the API |

All enqueue requests also accept an optional `correlation_id`. Job states are
`pending`, `running`, `succeeded`, `failed`, `cancelled` and `superseded`. Inspect
`attempts`, `claimed_by`, `result`, `error` and `error_code`. Lapsed leases are
retried subject to the implementation's attempt ceiling; cancellation is not an
artifact deletion or a serving rollback.

A failed job's `error` is a safe message (ClearView C2, migration 0047). When
the builder classified the failure's cause, `error_code` carries a stable code
from the [build-job failure codes](../api/errors.md#build-job-failure-codes);
key on it, not on `error`. A failure without a classified cause, recorded before
migration 0047, or written by a v1.4 builder during rollout reads as a generic
build-failure message with no `error_code`. Those rows keep their original text
in `index_build_jobs.error` for the operator, and the builder logs every cause.
This changes displayed text: v1.4 returned the stored string, including database
driver text.

Queued builds write only under their current claim. A direct job commits its
logical version, together with the job and claim generation that built it, only
while that claim is current. Each artifact attempt a job starts is linked to the
claim, and before anything is catalogued or uploaded the job records one
publication intent: the manifest's object key and SHA-256. Each of these writes
locks the job row and rechecks its state, generation and holder, so it
serializes with cancellation, completion, reclaim and expired-claim cleanup.

Once a claim is superseded, its execution commits and publishes nothing new,
even on a replica restarted under the same instance name. If it had already
recorded an intent, that execution or the reconciler may finish only that
manifest. An existing object at the key must match the recorded digest; a
different object is left in place and the intent is recorded as `failed`. The
superseded claim never binds the artifact. A rebuild or backfill under the
current claim that finds the verified artifact fills the empty `staged` slot.
The newer claim of the SAME job does not defer to an attempt that one of its
own earlier claims still holds (`running` or `sealed`, with a live lease):
it waits, rechecking each second at a safe boundary, until that attempt
publishes (and then binds the verified artifact itself), fails or lapses
(and then builds the version). A cancel, lost lease or drain stops the wait.
An attempt held by a different job is deferred to as before, so if such a
job reported `deferred`, enqueue it again. Synchronous rebuild, backfill and
verify endpoints are unchanged. The records are kept in
`index_version_job_commits`, `index_build_attempt_jobs` and
`index_build_publication_intents` (migration 0043).

Cancellation is cooperative (ClearView R6). Cancel commits `cancelled` at once,
with the same `ok` response and state v1.4 returned, and frees the target, so the
same build can be enqueued again immediately; nothing waits for the old worker.
Cancel updates the job row and so takes the same lock as the fenced writes
above: a write that commits first is kept, one that comes later writes nothing.
The running worker learns of the cancel at its next safe boundary and stops
there, which frees its builder slot. The boundaries are before each source of a
direct build (extraction, chunking and embedding of one source are one unit),
between the PostgreSQL commit and the artifact attempt, between the versions of
a backfill, before seal, before the publication intent and before upload. The
job-lease renewal also stops the worker when a renewal is refused. A renewal
that fails with an error leaves the lease uncertain: the worker keeps going
only after it has revalidated the claim against PostgreSQL at the next
boundary, and every shared write still rechecks the claim under the row lock.
Inside one source's extraction, a queued direct build depends on the
extractor. With the opt-in child-process PDF extraction
(`MUNARIUM_PDF_EXTRACTION=isolated`, R3), the worker's stop signal cancels the
extraction: the child is killed and reaped at once, or a document still waiting
for a child slot is not started, and the build stops without committing
anything, which frees its slot. The default `inline` profile and the other
in-process extractors cannot be interrupted: the worker holds its slot until
that source's parse returns and stops at the next boundary.

What a stopped job leaves depends on which commit won:

| Order of commits | Cancel response and job state | What the job leaves |
|---|---|---|
| Cancel before any claim | `ok: true`, `cancelled` | No worker, no version, an empty `recorded` history. |
| Cancel after claim, before a version's publication intent | `ok: true`, `cancelled` | No manifest from that generation for the version. Its attempt is `failed` and only its own staging is removed. A direct build stopped after its commit keeps that logical version, attributed to the job. Earlier versions of a backfill stay published. |
| Publication intent, then cancel | `ok: true`, `cancelled` | Only the recorded manifest may finish, through the worker or the sealed-attempt reconciler; it is never bound by that generation. Until then its outcome is `unknown`. |
| Completion before cancel, or a repeated cancel | `ok: false`, existing state | The recorded outcome. Nothing new is published or reconciled. |

A queued backfill or rebuild records the versions it selected before starting
the first one. `GET /v1/index-build-jobs/{job_id}/versions` pages a job's
per-version outcomes for the caller's tenant, ordered by version ID. Each entry
reports whether this job committed the logical version (`logical_version`), any
`disposition` (`reused`: a verified artifact already existed; `deferred`: another
attempt held the plan), the newest linked attempt, `manifest` (`none`, `unknown`
while an intent is unresolved, `published`, `converged` or `failed`), the
artifact's `catalog` state and whether `staged` binds it. A selected version
with no attempt, intent or disposition was never reached. `history` is
`recorded` when every claim of the job kept these records, so an empty page
means the job did nothing; `unavailable` for a job only a v1.4 builder claimed,
where an empty page means unknown; and `partial` when the two were mixed. No
job activates an index, and recovery never changes the job's terminal state.
The records are `index_build_job_runs` and `index_build_job_versions`
(migration 0044).

The three ClearView job reads (`versions`, `progress` and `events`) validate the
`job_id` path segment, and the `versions` cursor, before any work: 1 to 200
characters, an ASCII letter or digit followed by letters, digits, `.`, `_`, `:` or
`-`. Every job and index version ID Server has issued has that form. A malformed
value is 400 `invalid-input`; the v1.4 job routes are unchanged.

#### Progress and event history

Before a claim, a pending direct job can show `waiting_memory` on
`GET /v1/index-build-jobs/{job_id}/progress` and the job detail page.
It records a builder waiting for preparation memory. A claim or cancellation
clears the marker. A builder also withdraws its wait when draining or switching
jobs. If the process stops abruptly or loses its database connection, the
last reported phase can persist until the next claim or cancellation.
A lapsed claim retains its last recorded progress until reclaimed.

A queued build records its progress on the job row at the same safe boundaries
it checks for cancellation (ClearView R9): `phase` (`extracting`, `versions`,
`sealing`, `publishing` or `uploading`), `units_done` and `units_total` (sources
for a direct build, versions for a backfill; a rebuild has none) and
`last_advance_at`. The write requires the claim's node and generation, so a
superseded holder, even one restarted under the same instance name, cannot write
progress; it is how the build learns that it has been cancelled or superseded.
Counts never decrease within a claim, an unknown total is absent rather than
zero, and a new claim starts with no progress. `GET /v1/index-build-jobs/{job_id}/progress`
returns it with the generation it belongs to.

Database triggers on `index_build_jobs` record each meaningful transition in
`index_build_job_events` (migration 0046): enqueue, claim or reclaim, a change of
state and a change of progress phase. Heartbeats, progress counts and a repeated
completion or cancel record nothing. Because a trigger writes the event, it
commits or rolls back with the change, and a v1.4 writer's transitions are
recorded too. Each job numbers its events 1, 2, 3, and so on.
`GET /v1/index-build-jobs/{job_id}/events` pages them oldest first and returns a
`next_cursor` bound to the tenant and job; keep polling with it for newer events.

The table keeps the newest events for each tenant, independently of other
tenants, and prunes older ones in the writing transaction. A prune skips an
old event that a concurrent transaction is already pruning rather than
waiting for it (migration 0086), so two job changes never block or deadlock
on each other's prune; if that transaction rolls back, the next event for the
tenant prunes the rows it held. When events after
your cursor were pruned, including when none of them survive, the page reports
`gap: true`. A job created before migration 0046 also reports a gap for its
unrecorded earlier history. The job row's state and outcome never depend on the
event history. The bound is set database-wide from
`MUNARIUM_DATASTORE_JOB_EVENTS_PER_TENANT` on a builder at startup; unset leaves
the stored value. The default of 1,024 events per tenant is provisional: event
rates, storage, read and prune cost and the history window operators need have
not been measured yet, so treat it as a placeholder and review it before relying
on long histories.

The operator console shows the same reads for the caller's tenant (ClearView
U12, `mgmt` role). `/admin/build-jobs` lists the newest 50 jobs, as
`GET /v1/index-build-jobs` does, and `/admin/build-jobs/{job_id}` shows one
job's state, its labelled progress (for example "3 of 10 sources", or "3
sources done, total unknown"), the last advance, its event history oldest
first and its per-version outcomes. The page says "older history pruned" when
the events read reports a gap, and "history unavailable" for a job only a v1.4
builder claimed. A read that fails is shown as unavailable rather than as an
empty list. The page reloads every five seconds while the job is pending or
running. The reloads do not count as console activity, so a console session
left on the page still ends at its idle limit. It is read-only; cancel a job
through the API or `mmctl`.

#### Fair claiming across tenants

By default a builder claims the oldest eligible job across all tenants, so a
tenant that enqueues hundreds of backfills is served to completion before a job
another tenant enqueues afterward. With `MUNARIUM_DATASTORE_JOB_SCHEDULING=tenant_fair`
the builder gives each tenant with eligible work an equal turn: the tenant served
least recently (a tenant never served goes first) claims its own oldest eligible
job, with the job ID breaking ties. A turn is one committed claim. The tenant's
position (`index_build_tenant_turns`, migration 0045) advances in the claiming
transaction, so a claim that rolls back leaves the turn available, and the claim
locks the tenant's turn with the job row, so two builders never spend one turn
twice; the second takes another tenant, or nothing on that poll if only one
tenant has work. Both modes claim pending jobs and reclaim expired leases with
attempts remaining, with the same generation fence. Expired-claim cleanup never
consumes a turn. Equal claims are not equal worker time: builds of different
lengths still take different shares.

The fair claim sorts eligible jobs by tenant turn. On a local PostgreSQL 16
container with 10,000 pending jobs across 100 tenants, one claim's selection
took about 23 ms, against about 11 ms for the FIFO selection over the same rows.
That single run is indicative only; measure at your own queue depths before
enabling it.

For scripted CLI polling, `datastore jobs get` returns exit 0 for `succeeded`,
4 for `failed`/`cancelled`, and 3 otherwise, including `superseded`. Read the
state to avoid polling a superseded job forever. Synchronous `verify` and
`backfill` use exit 3 for failed verification or incomplete coverage.

Direct builds create a candidate logical version and artifact; do not assume a
completed job activated it. The current direct-job defaults are `max_chars=400`
and `watermark_seq=0`. Supply values appropriate to the intended build and inspect
the returned `index_version_id`, `committed` and `expected_active`. Verify shape
and retrieval behavior before production use; direct building is not a substitute
for the runbook's approval and acceptance process.

### Enroll builds in the reuse recipe

Set `MUNARIUM_INDEX_RECIPE=reuse@1` after applying migration 0090. The
default is `legacy`. Drain older builder replicas before enabling the recipe.
Ordinary and runbook builds use the Server setting. Direct and semantic jobs
record the choice at enqueue. The new recipe binds the effective `max_chars`
and the selected `para@2` or `exact@1` chunker. Existing index IDs and pins
remain readable. Verify and activate new versions through the scope's usual
approval steps.

Legacy direct `para@2` builds can publish conflicting artifacts under one
`idx2-` ID if one collection snapshot is built with different limits and those
limits produce different chunk counts. Keep the same `max_chars` for legacy
retries. Enroll and rebuild with `reuse@1` before changing that limit on the
same inputs.

The extraction cache key combines tenant, collection, verified source SHA-256
and the extraction descriptor digest. The descriptor covers the ordered
extractor versions and limits, isolation profile, OCR escalation policy and
provider identity, media type, and file suffix for located extraction. Changing
these inputs invalidates the relevant entries. A chunker limit change can reuse
the same extraction and builds a new index. Cache hits bind the current source
ID and path, and recheck denial for that source and the collection.

The cache is available for PostgreSQL source blobs and uses the same database
at-rest policy. Admission requires a complete, successful extraction from bytes
that match the snapshot hash. OCR results and unlocated PDF text stay on the
extraction path because they can omit pages. Shape-only indexes and other source
backends use the recipe identity and verify fetched bytes without caching.

Successful PostgreSQL deny-and-erase cleanup removes linked cache entries for
the source's earlier revisions as well as its current one. [Source retention](../ops/source-retention.md)

#### Choose extraction cache sizes

New installations allow 128 MiB of text (`extraction.text_bytes`) and
16 MiB of encoded coordinates (`extraction.coordinate_bytes`) per entry.
If either value is too large, the build keeps the extraction, skips the
write and logs the limit name. A cache hit reserves five times the text
bytes plus eight times the encoded coordinate bytes for database and
decoder buffers. The largest old entry needs 92,274,688 bytes (88 MiB).
The largest new entry needs 805,306,368 bytes (768 MiB). Both fit in the
default 1 GiB process pool. An explicit `MUNARIUM_REQUEST_MEMORY_BYTES`
can be as small as one byte. If the entry would exceed the entire pool,
Server immediately reports `request.memory_bytes` and both byte counts.
Increase the pool within host capacity before retrying.

A temporary shortage waits within the extraction queue wait (120 seconds
by default). Cancellation stops the wait. No cache row, source lock,
transaction or database connection is held during the wait. Server checks
denial and sizes again before reading. An eviction during this wait permits
local extraction only when no configured provider supports the media type.
Otherwise the build defers, avoiding a repeated paid call. An optional
cache write skips a busy pool and keeps the extraction.

Migration 0125 keeps 16 MiB and 1 MiB on databases with existing sources,
collections, indexes or cached results. The console and `GET /v1/limits`
show the active sizes and the new defaults. Allow for up to 127 MiB of
additional storage per eligible revision before adopting them. This
decision leaves extraction identities and stored results unchanged.

During a rolling upgrade, keep the old cache sizes while any older binary
can serve or build. If the database was empty when migration 0125 ran,
hold new submissions and builds until all replicas have upgraded.

After upgrading every replica and builder, use the
[database operator's review procedure](document-intelligence.md#review-document-defaults)
with `--switch larger_cache`. Builds can continue. Restart each process to
write larger entries. During that restart a capable process still using the
small write limits checks the stored choice before reading an oversized hit.
It reserves memory for the full result and defers if the pool cannot admit
it. The extraction profile and cache key stay the same.

Adoption is one-way. Entries above the previous bounds stay intact until
normal cleanup or pruning. There is no command to lower the limits or
delete entries as part of adoption. A binary missing migration 0128 refuses
startup on this schema. A rollback to such a binary requires a compatible
database backup. Pruning alone cannot restore schema compatibility.

#### Prune the extraction cache

Each eligible content revision can add a cache row of up to 144 MiB of
text and coordinates, plus database and index overhead. Old revisions can
accumulate without a total size limit in a frequently edited collection.
Automatic eviction is follow-up work. The cache records neither creation nor
last-use time, so this procedure prunes by current source revision.

Run the transaction periodically for each enrolled collection during a
low-traffic maintenance window. In `psql`, set `ON_ERROR_STOP` and supply
`tenant` and `collection_id` as variables. The table locks let plain reads
continue and prevent changes to source revisions and cache links while the
prune runs. If the lock statement reports contention, roll back and retry
in a later window.

```sql
BEGIN;

LOCK TABLE sources, collection_sources, extraction_cache, extraction_cache_sources
    IN EXCLUSIVE MODE NOWAIT;

DELETE FROM extraction_cache AS cache
WHERE cache.tenant_id = :'tenant'
  AND cache.collection_id = :'collection_id'
  AND NOT EXISTS (
      SELECT 1
      FROM extraction_cache_sources AS link
      JOIN collection_sources AS binding
        ON (binding.tenant_id, binding.collection_id, binding.source_id) =
           (link.tenant_id, link.collection_id, link.source_id)
      JOIN sources AS source
        ON (source.tenant_id, source.source_id) = (link.tenant_id, link.source_id)
      WHERE (link.tenant_id, link.collection_id, link.content_sha256, link.descriptor_sha256) =
            (cache.tenant_id, cache.collection_id, cache.content_sha256, cache.descriptor_sha256)
        AND source.content_hash = encode(cache.content_sha256, 'hex')
  );

COMMIT;
```

An entry stays if any linked source is still bound to the collection with
that content hash. Deleting a cache row cascades to its source links.
`source_blobs`, index versions, chunks and pinned artifacts keep their
independent lifetimes. PostgreSQL vacuum makes deleted row space reusable.
A subsequent build can extract the text again if the same bytes are ingested.

## 6. Prewarm, promote and select Datastore serving

Change the Server's `MUNARIUM_RETRIEVAL_MODE` to `datastore` in Compose and recreate
the Server. Keep all other Datastore settings and volumes. With no scope selected
for Datastore yet, existing traffic continues to use PostgreSQL. The Datastore
warmer runs in this mode and can prewarm staged candidates while that remains true.

Read and change selectors with their current generation. A missing row is a first
creation; an existing row requires compare-and-swap. This helper accepts only a
404 as a missing selector, preserving other errors:

```powershell
function Set-CollectionEngine([string]$Engine, [bool]$Prewarm) {
    $current = $null
    try { $current = Get-DatastoreJson "/v1/retrieval-rollout/collection/$collectionId" }
    catch { if ([int]$_.Exception.Response.StatusCode -ne 404) { throw } }
    $request = @{
        scope_kind='collection'; scope_id=$collectionId; serving=$Engine
        prewarm_staged=$Prewarm; reason='datastore guide validation'
    }
    if ($null -ne $current -and $current.generation -gt 0) {
        $request.expected_generation = $current.generation
    }
    Send-DatastoreJson Put '/v1/retrieval-rollout' $request
}
Set-CollectionEngine postgres $true
```

Allow at least one warmer sweep and inspect `/admin/storage` for readiness and
fleet observations. `prewarm_staged` is a background request, not proof that files
are already open. If status has no staged candidate, bind the reviewed verified
artifact with `POST /v1/index-artifacts/{index_version_id}/bind`, supplying
`slot: staged`, `artifact_id` and, when replacing a slot, its `expected_generation`.
Use `shadow` instead of `staged` for a shadow candidate. Never directly bind the
`serving` slot.

Promote each inspected staged candidate using the generations just read:

```powershell
foreach ($indexId in $requiredVersions) {
    $status = Get-DatastoreJson "/v1/index-artifacts/$indexId"
    $staged = @($status.bindings | Where-Object slot -eq 'staged')
    if ($staged.Count -ne 1) { throw "Inspect and bind a staged candidate for $indexId" }
    $serving = @($status.bindings | Where-Object slot -eq 'serving')
    $servingGeneration = if ($serving.Count) { $serving[0].generation } else { 0 }
    Send-DatastoreJson Post "/v1/index-artifacts/$indexId/promote" @{
        expected_staged_generation=$staged[0].generation
        expected_serving_generation=$servingGeneration
        reason='verified local datastore candidate'
    }
}
Set-CollectionEngine datastore $false
```

A stale generation is a reason to re-read and review what changed, not to blindly
retry with whatever number now succeeds. The rollout to Datastore checks that
every serving-required logical version has a verified serving binding. PostgreSQL
rollback does not require that completeness check.

The selector API accepts `scope_kind`, `scope_id`, `serving`, `prewarm_staged`,
`expected_generation`, `reason` and `required_versions_policy`. Scope kinds are
`collection` and legacy `shape`. The only currently settable required-version
policy is `active_pinned_and_horizon`; omit it to use that default. Do not weaken
the policy to bypass a missing historical artifact. Repeat the procedure for
each corpus scope; there is no single whole-corpus selector.

Promotion and logical activation differ. This walkthrough keeps the previously
active logical index, so no activation call is needed. For a **new** logical
version in a Datastore-routed collection, build, verify and promote it first.
Where an expectation wants the staged artifact open, or
[search Servers](../ops/search-servers.md#new-versions-of-an-index) answer, the
first promotion is refused and has the artifact opened: send it again after a
minute. Then call `POST /v1/collections/{id}/activate-index` with `index_version_id` and
`expected_active`. The latter is the active logical version you read before the
change, or null for no active version. Check `activated: true`; a mismatch can
return HTTP success with `activated: false` and leave the pointer unchanged.

## 7. Prove serving, recreation and rollback

Wait for readiness after rollout, then repeat a known query through the actual
application endpoint. For the starter corpus:

```powershell
$session = Invoke-RestMethod "$base/v1/runbooks/starter@1/sessions" -Method Post -Headers $headers
$query = @{query='Who handles invoice questions?'; complete=$false}
$answer = Send-DatastoreJson Post "/v1/sessions/$($session.session_id)/turns" $query
if (-not @($answer.hits | Where-Object {
    $_.source_path -eq 'starter/billing.txt' -and $_.text -match 'billing team'
}).Count) { throw 'Expected evidence missing' }
$answer.envelopes | ConvertTo-Json -Depth 12
```

Inspect the retrieval envelopes as well as the hits. The envelope reports the
logical `index_version`; it does not itself identify the physical artifact or
engine. Verify that index's serving binding, the collection selector and the
effective mode of the replica handling the request together. A selector row
alone is not proof that a process is running the correct mode. Compare evidence coverage, ranking,
citations and latency against the PostgreSQL baseline on your real corpus.
This lexical starter query needs no AI provider key or paid model request.

Recreate only the Server, retain both volumes, wait for readiness and repeat the
query. Also read the ledger fact created in getting started. Verify every serving
replica after a multi-replica restart; a load-balanced request samples only one.
Exercise existing sessions as well as fresh sessions to test retained version pins;
use each existing session's original tenant and `X-Munarium-Uid` owner.

Rollback the collection using the same authenticated management path:

```powershell
Set-CollectionEngine postgres $false
```

Verify the selector, readiness and the query again. Keep PostgreSQL indexes and
source data available so this recovery path remains usable. A broken Datastore
replica may have left public ingress; retain an authorized internal route to
the API for rollback. If necessary, change the process mode to `postgres` and
recreate it to regain service, then update the scope selectors before attempting
Datastore again. Authentication and generation checks still apply to rollback.

Do not delete a volume or edit immutable artifacts to fix an integrity failure.
Rebuild a candidate from authoritative data, verify and promote it, or keep that
scope on PostgreSQL while diagnosing the cause.

## 8. Fleet gates, operations and capacity

All serving replicas need access to the same durable catalog and L2 objects.
Give each replica its own L1/L0 caches and unique instance identity. Cloud L2
supports separate replicas more naturally than a Docker named volume confined
to one host. Give builders sufficient staging disk and permission to publish;
readers need permission to hydrate and open artifacts.

Promotion consults the environment's `retrieval_plane_expectations`: plane,
deployment revision, required mode, minimum fresh ready nodes and minimum nodes
with the staged artifact open. A promotion that is refused because the artifact
is not open has it opened, so a later one can pass. This needs a collection
served from the datastore or with `prewarm_staged`. The gate uses node and residency snapshots;
nodes older than 120 seconds are stale in this implementation. Set accurate
`MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`, `MUNARIUM_DEPLOYMENT_PLANE` and
`MUNARIUM_DEPLOYMENT_REVISION` on the serving fleet.

No expectation rows means promotion has no declared fleet gate and proceeds on
catalog checks alone. That is the local single-replica walkthrough's posture,
not proof of a production fleet rollout. Environment expectations are deployment
automation/DBA-managed state; this Server exposes no public expectation-write
API or `mmctl` command. Coordinate those records with deployment automation and
the [store schema/implementation](../../src/munarium-store-pg/src/rollout.rs).
Do not remove expectations merely to make a blocked promotion succeed.

Observe `/admin/storage` for effective mode, capabilities, fleet discrepancies,
cache and shadow information. Use `/readyz` for admission and the internal ops
listener's `/metrics` for build/query monitoring. Rehearse disk pressure, missing
L2 access, corrupt artifact refusal, cold restart, stale fleet and rollback in an
isolated deployment. Avoid destructive fault injection against the only copy of
an artifact or a live production volume.

Size disk for durable artifacts, hydrated active/historical versions and peak
concurrent build workspace. L1 watermarks do not cap L2 or staging growth. Size
open-shard capacity from the working set and memory/file-handle measurements;
increasing it blindly can trade disk thrashing for memory pressure. Changing the
approximate-vector threshold or the search list only affects future builds. Validate
recall and ranking on held-out queries before promoting their physical artifacts.

### Exact or approximate vectors

An exact search compares the query with every passage of a version and finds
the nearest ones. The graph of an approximate index (DiskANN) compares a few
thousand and misses some. How many it misses depends on the vectors:

| Vectors of 768 numbers, made for the measurement | Passages | Of the ten nearest, list 100 | list 200 |
|---|---:|---:|---:|
| about 250 passages around each of many centres | 100,000 | 0.99 | 1.00 |
| 32 free directions in the 768 numbers, and noise | 100,000 | 0.97 | 1.00 |
| the same | 250,000 | 0.95 | 0.99 |
| random directions | 100,000 | 0.10 | 0.18 |

Embeddings of real text are not random, and no real embeddings were measured.
Builds of 1.7.0 record a list of 200 (`MUNARIUM_DATASTORE_VECTOR_SEARCH_LIST`).

An exact search takes processor time for every passage. One search took
0.018 s of a Server's processor at 100,000 passages, 0.029 s at 250,000 and
0.042 s at 500,000, and about 0.01 s of the database beside it (768 numbers,
4 processors, one search at a time). At 500,000 passages its p95 was 62 to
72 ms, and it found all of the ten nearest passages in 100 questions. The
graph with a list of 100 took 0.01 s of the Server at 250,000. The operating
system must keep the vectors in its file cache, about 3 KB for a passage of
768 numbers: 1.55 GB at 500,000. Below the threshold, 500,000 passages of a
version by default, a build is exact.

To see what the graph finds with your questions, compare it with exact vectors
in a second collection. The first collection has a graph only if its version
reaches the threshold. Ingest the same documents into the second collection and
build it on a builder started with
`MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD=off`. Then
[promote the artifacts of both collections and select Datastore](#6-prewarm-promote-and-select-datastore-serving)
for both: until then PostgreSQL answers, which is exact for both. Ask both the
same questions with `POST /v1/search` and `disclose_execution: true`, check that
every answer reports `execution.engine` `datastore`, and compare the passages
by source path and text. Building the same version again does not do this: a
version whose index is in parts keeps the plan that it was built with.

### Memory of open indexes

An open index keeps in memory what finds a passage: one byte for each number
of its vector, the graph of an approximate index, and about 40 bytes of
identifiers. A passage with 1,024 numbers takes about 1.3 KB, with 256 numbers
about 0.5 KB. Text and full vectors stay in the files of the L1 cache. The
system reads them when a search needs them and keeps them in free memory. An
answer has the same distances as before, because the nearest passages are
compared with their full vectors. An exact search finds the same passages as
before.

`MUNARIUM_DATASTORE_L0_BYTES` is the memory that a Server gives to open indexes.
When they need more, the index used longest ago is closed, and its next search
waits until it is open again. The index in use stays open, also if it is larger
than the limit. By default the limit is one quarter of the request memory and
at least 256 MiB, which is also the value without a container limit. For large
collections, set it to what the indexes in regular use need, and leave room for
the file cache. `GET /v1/reports/scale` shows the limit and the use as cache
`l0` and counts them with the other memory of the process.

Use fast local storage for
`MUNARIUM_DATASTORE_LOCAL_ROOT`: a search of an index whose files are not in
memory waits for single reads. If the disk cannot read such a file, the Server
process ends, where before only the search failed. Do not change or shorten the
files below this directory while Server runs. An artifact that L1 removed uses
its disk space until its index is closed. On Windows, text and full vectors
remain in memory.

### Indexes in parts

A new version of a collection usually differs from the active one in a few
documents. Its build then seals only the documents that changed. The new
artifact, the head, lists the artifacts of the active version that it keeps,
and for each of them the documents that no longer count. Search reads the head
and the kept parts as one index: scores use the statistics of all counted
passages, and an answer is the same as from one complete artifact when the
vector search is exact. An approximate search runs in each part, so it can
find other passages than in one artifact.

A part is written again when more than 30 % of its passages no longer count,
when it holds a document that was denied since, or when it is small beside the
new content. The number of parts therefore stays small. All documents are
sealed again for the first version, for a version with other analysis or
embeddings, and if the active version has no promoted or staged artifact with a
table of documents. A shape index without a collection always gets one artifact.

Content of more passages than one part may hold is sealed in several parts, one
after another and the head last. The build then holds the text and vectors of
one part at a time, not of the whole collection. A passage of 1,000 characters
with 256 numbers takes about 2 KB, without the indexes that are made from it.
Lower `MUNARIUM_DATASTORE_PART_PASSAGES` if a builder has little memory. A direct
build still prepares the whole collection in memory first, unless
[`MUNARIUM_DATASTORE_DIRECT_SPOOL`](#postgresql-direct-build-preparation) is
`enabled`. If a build
stops, no incomplete index is bound, and the next build of the same version
keeps the parts that are ready.

Server checks each part like any other artifact. If one part is missing,
damaged or blocked, the whole index is refused.

Consequences for operation:

- **Keep the objects of every part.** An index of today can need an artifact
  that was built for a version retired long ago. The table
  `index_artifact_members` lists the parts of each head. Do not delete
  artifacts from storage by the age of their version. Server can
  [remove what nothing uses](#removal-of-unused-index-files).
- **Updates.** A build makes parts only while every live Server of the
  deployment reports that it can search them. During a rolling update from
  1.6.0 each build therefore still makes one complete artifact, and the log
  says why.
- **Going back to an older release.** An older Server refuses an index in
  parts. Before you return, set `MUNARIUM_DATASTORE_PART_PASSAGES=off`, build
  a new version of each affected collection and promote it, or route the
  collection to PostgreSQL. This query names the affected versions:

  ```sql
  SELECT DISTINCT b.tenant_id, b.index_version_id
    FROM index_artifact_bindings b
    JOIN index_artifact_members m USING (tenant_id, index_version_id, artifact_id)
   WHERE b.slot = 'serving';
  ```

- **Bounded sealing** (`MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES`) always makes one
  complete artifact.

### Removal of unused index files

Every new version of a collection adds files to the artifact store. Server
removes the files that nothing uses any more, if you set
`MUNARIUM_RECOVERY_WINDOW_DAYS`. If sessions never expire
(`MUNARIUM_SESSION_IDLE_TTL_SECS=0`, the default), you must also set
`MUNARIUM_DATASTORE_RETIRED_RETENTION`, because a session keeps using the version
with which it began. Without these settings Server removes nothing, the
store grows with every version, and every old version stays searchable. With a
daily change of 1%, the store then grows by about 6% of the index each day
(calculated, not measured).

The removal has two parts:

1. **An old version is given up.** This happens when it has not been active, and
   no operator has bound or promoted one of its artifacts, for
   `MUNARIUM_DATASTORE_RETIRED_RETENTION`. A search that names the version is
   then refused with the answer that it is no longer kept. If you must search old
   versions for years, set the retention to years.
2. **Its files go** when the recovery window has passed after that. So a
   database that you restore to a time inside the window still finds them. One
   more window later Server looks at each place again, in case a build that had
   stood still wrote there.

These versions stay, whatever their age:

- the active version, and the last active version before it, so that you can go
  back. The last active version goes too if it has passages of a document whose
  erasure was ordered;
- a version with an artifact in the slot `shadow`, and one that an inference
  binding names or that waits for the search Servers;
- the newest version with a given content of a document that has a hold;
- each artifact that a version in use lists as a part, whatever its age.

[`munarium-server erased-index-files`](../ops/source-retention.md#index-files-with-erased-passages)
names the files that still have passages of an erased document.

An open build of a version keeps that version. If you need a version again after
it was given up and PostgreSQL still has its passages, build its artifact again.
It gets a new ID.

**Some versions cannot be built again.** PostgreSQL does not have the passages of
a version that keeps them
[only in the parts of its index](#passages-only-in-the-parts-of-an-index), and
the `retireOld` step removes the passages of old versions. The files of such a
version can be the only copy that Server has of its passages. Server still gives
it up. It then logs a warning that names the version, and for a version that was
bound it records this in the `retire` event of `index_artifact_binding_events`.
Searches and activation of the version tell you to build a new version from the
originals: give the build a `watermark_seq` that no version of the collection
has, and activate the new version. It has the documents that the collection has
now, not those of the old version. If you must search old versions of this kind,
set the retention to years before you set the recovery window.

Nothing is given up while an older Server is running, or was seen lately and did
not report this ability. All Servers except search Servers share the removal. Each one
removes as many artifacts at the same time as `MUNARIUM_DATASTORE_REMOVALS`
says. The Servers need the right to list and delete objects in the artifact
store. Mode `postgres` removes nothing.

`munarium_index_artifacts_waiting` and `munarium_index_artifacts_waiting_bytes`
show what waits for the end of the window. The table `index_artifact_removals`
has one row for each artifact, with the times. If the object store keeps earlier
versions of objects, a rule of the bucket must remove them. An incomplete upload
also needs a rule of the bucket.

### Changed passages in PostgreSQL

PostgreSQL holds the passages of each index version, also in Datastore mode,
unless they are [only in the parts of the index](#passages-only-in-the-parts-of-an-index).
From 500,000 passages on, a new version of a collection stores only the
passages of new and changed documents. It reads all others from an older
version that has all its passages, its base. Searches, verification, exports
and certified answers read both, so a version answers as if it were complete.
A build in PostgreSQL also skips reading the unchanged documents again. A
direct build still reads them.

`MUNARIUM_INDEX_CHANGED_ROWS_FROM` sets another number of passages, and `off`
stores every version completely. A build stores a complete version by itself
when more than 30 % of the documents or passages changed, when the base holds a
document that was denied since, when the base was read with other settings, and
for semantic indexes.

- **Retiring.** The `retireOld` step keeps the passages of a base while a
  version that is not retired reads them. They go with a later run, after a
  complete version is active.
- **Updates.** Builds store changes only while every live Server of the
  deployment reports that it can read them. During a rolling update from 1.6.0
  each version is therefore complete, and the log says why.
- **Going back to an older release.** An older Server would find only the
  changed documents of such a version. Before you return, set
  `MUNARIUM_INDEX_CHANGED_ROWS_FROM=off` and build each affected collection
  again. If its documents did not change, this copies the missing passages into
  the active version. This query names the affected collections:

  ```sql
  SELECT v.tenant_id, v.collection_id, v.id
    FROM index_version_bases b
    JOIN index_versions v ON v.tenant_id = b.tenant_id AND v.id = b.index_version_id
   WHERE v.active;
  ```

  The database refuses to delete the passages of a base that is in use, also
  for a Server of an older release.

### Passages only in the parts of an index

For a very large collection, PostgreSQL can stop holding passages. Set
`MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM` to a number of passages. A queued direct
build of that size or above then writes them only to the parts of the index in
the artifact store. PostgreSQL keeps one row for each document, with the number
of its passages and a digest over them. Smaller collections do not change. The
setting is `off` by default.

A build does this only if all of these are true. Otherwise it stores the
passages in PostgreSQL as before, and the log says why:

- The build prepares its passages in the spool
  (`MUNARIUM_DATASTORE_DIRECT_SPOOL=enabled`), and the builder does not set
  `MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES`.
- The parts are in an object store: `MUNARIUM_DATASTORE_ARTIFACT_STORE` is `az`,
  `s3` or `gcs`.
- The selector of the collection says `datastore`.
- Every live Server, also one that only builds, has
  `MUNARIUM_RETRIEVAL_MODE=datastore` and is of release 1.7.0 or later.

Server does not start with this setting unless `MUNARIUM_RECOVERY_WINDOW_DAYS`
is set.

A present collection moves with its next queued build. If no document changed,
give the build a `watermark_seq` that no version of the collection has, for
example the newest sequence number of the ledger. With the number of an older
build, Server finds that version and changes nothing:

```sh
mmctl datastore jobs enqueue direct <collection-id> --watermark <number>
```

The build keeps the parts of unchanged documents. Questions read the old version
until you activate the new one. The passages of the old version leave PostgreSQL
when it is retired.

This build reads every document of the collection again, which takes time. Plan
it like the first build of the collection.

**It can cost money again.** If a document intelligence service is configured,
each document that Server cannot read itself, such as a scan, goes to the service
again and is billed again. The extraction cache never holds such a result. This
query shows how many documents that is at least. A document for which the service
found no text is billed too and is missing in the number:

```sql
SELECT count(*) FROM collection_sources c
  JOIN sources s ON s.tenant_id = c.tenant_id AND s.source_id = c.source_id
 WHERE c.tenant_id = '<tenant>' AND c.collection_id = '<collection-id>'
   AND s.extraction_method = 'ocr';
```

Without such a service the build makes no paid call. Server computes the vectors
of a direct build itself. Text that Server extracted itself comes from the
extraction cache only with `MUNARIUM_INDEX_RECIPE=reuse@1` and originals in
PostgreSQL. Otherwise Server extracts it again, which costs only time.

- **Backup.** The artifact store then holds the only copy of these passages that
  Server uses. Protect it like the database. Without a part, the collection has
  to be built again from its originals, as a new version.
- **Old versions.** With
  [removal of unused index files](#removal-of-unused-index-files), an old version
  of this kind cannot be built again after it is given up.
- **Search.** Only the parts can answer. A search that would read PostgreSQL gets
  `datastore-unavailable` and never an empty answer. Server activates such a
  version only if the selector says `datastore` and a verified artifact has the
  `serving` binding. It refuses to change the selector back to `postgres` while
  such a version is active.
- **Certified answers.** They work as before. A certificate also ends when
  another artifact serves the version, or when Server needs it while a part is
  reported as damaged or is no longer verified.
- **Going back.** Set the variable to `off`, build the collection again with a
  new `watermark_seq` and activate the new version. PostgreSQL then holds its
  passages. Do this also before you return to an older release.
  This query names the affected collections:

  ```sql
  SELECT v.tenant_id, v.collection_id, v.id
    FROM index_passage_places p
    JOIN index_versions v ON v.tenant_id = p.tenant_id AND v.id = p.index_version_id
   WHERE v.active;
  ```

**Semantic indexes.** A `semantic` job does the same under the same conditions.
What counts is the size of the active version. The passages and the learned
vectors are then only in the parts. Promote the staged artifact before you enroll
the collection, as after a direct build. The builder holds one part in memory.
With 1,024 dimensions, the vectors of 500,000 passages take 2 GB.
`MUNARIUM_DATASTORE_PART_PASSAGES` sets the size of a part.

A semantic job pays the embedding endpoint only for passages without a known
vector:

- The move of a present semantic index pays for no unchanged passage. The job
  takes its vectors from the semantic index that the collection built last, if
  that one has the same embedding space.
- Later jobs keep the parts of unchanged documents. If a part is small or almost
  a third of it changed, the job builds it again and pays for its passages again.
- A later release that changes the extraction profile costs money again. The
  next job seals the documents whose passage records change into new parts. It
  pays for their passages again, and a document that only a document intelligence
  service can read goes to that service again. The update to 1.7 is not such a
  case, because no earlier release keeps passages only in parts.
- PostgreSQL keeps the vectors of the part that is being built, and finished
  parts are kept. A job that starts again pays only for the request that was
  interrupted. A new job with other documents or another `watermark_seq` uses
  nothing of an unfinished one.

This form was tested with small collections. Its use with many millions of
passages was not measured.

### Mixed-version builders: drain before switching

A v1.4 builder does not take the job-row lock and does not record attempt links
or publication intents, so fenced and unfenced builders must not run the queue
at the same time. Record each step in the change record.

Before enabling builders with publication fencing:

1. Stop new claims on every v1.4 builder: unset `MUNARIUM_DATASTORE_BUILDER`, or
   set it to `disabled`, and recreate those processes.
2. Wait until their active work has drained, including sealed-attempt recovery:
   no `running` job claimed by a v1.4 node, and no `running` or `sealed` attempt
   owned by one. Cancel any job you do not want finished.
3. Only then enable `MUNARIUM_DATASTORE_BUILDER` on the new builders.

An artifact reclaim expires the old `running` attempt once its lease has lapsed
and starts a new attempt with a fresh tenant-scoped `att-` ID.

Before returning a v1.4 builder to service:

1. Stop new claims on every newer builder as above.
2. Drain current workers. Let running jobs complete, or cancel them and let the
   newer builder's cleanup fail any expired final claim.
3. Reconcile outstanding cancellations and publication intents. Keep a newer
   process running its reconciler until no attempt is `running` or `sealed` and
   no publication intent is `pending`.
4. Disable fair claiming: unset `MUNARIUM_DATASTORE_JOB_SCHEDULING` or set it
   to `fifo` on every builder. A v1.4 builder ignores the setting and claims
   FIFO. Fenced progress needs no switch: a v1.4 builder never writes it, the
   event triggers keep recording its transitions, and the progress read shows
   no phase for its claims.
5. Confirm that no retired holder can still write and that no active job needs
   the fence. These read-only queries must all return no rows:

   ```sql
   SELECT tenant_id, job_id, claimed_by, attempts
     FROM index_build_jobs WHERE state = 'running';
   SELECT tenant_id, attempt_id, owner_node_id, state
     FROM index_build_attempts WHERE state IN ('running', 'sealed');
   SELECT tenant_id, attempt_id, job_id, job_generation
     FROM index_build_publication_intents WHERE state = 'pending';
   ```

6. Resume legacy claiming only after those checks pass.

A v1.4.0 binary refuses to start against a database with migration 0043 or any
later migration, because it does not know them. Returning to v1.4.0 is therefore
by restoring the backup taken before the upgrade, as described in
[rolling back to 1.4.0](server-1.5.md#rolling-back-to-140); data written after the upgrade is lost.
Take that backup before the first 1.5 process starts. The drain above applies
while v1.4 and v1.5 builders share a database during the upgrade itself.

Back up PostgreSQL and durable source/artifact storage with a coordinated recovery
plan. A database restore can reference unavailable L2 objects; resolve those by
rebuilding or rolling scopes back, then verify serving-required completeness and
readiness. L1 and L0 are caches, not substitutes for backups. Follow the
[backup/restore runbook](../ops/backup-restore.md) for recovery sequencing.

## 9. Troubleshooting

| Symptom | What to check |
|---|---|
| Configured mirror/shadow, effective PostgreSQL | Artifact-store setting, catalog, writable local root and compiled engines; inspect degradation reason |
| Artifact backend reports `pg` unsupported | Use `file`, `az`, `s3` or `gcs`; source-store `pg` is a different setting |
| Cloud artifact creation fails with PostgreSQL sources | Cloud artifact client comes from cloud source configuration; use local file artifacts or configure matching cloud source/artifact stores |
| Permission denied on local files | UID 65532 ownership/access for the cache, staging and artifact directories |
| Job stays pending | Builder enabled on a worker with database and storage access; inspect worker logs and lease state |
| Verified artifact without a `staged` binding after a job was reclaimed | A superseded claim finished the manifest it had recorded but may not bind. Enqueue the rebuild or backfill again; under the current claim it reuses the verified artifact and fills the empty slot |
| Job `failed` with "its final attempt stopped renewing its lease" | Its third claim stopped renewing (worker crash, restart or partition). Inspect that worker's logs, fix the cause, then enqueue the target again. A v1.4 builder leaves such a job `running` until a newer builder fails it |
| Backfill responds successfully but is incomplete | Check every version outcome; retry deferred work and fix actual failed builds |
| Promotion rejected | Staged/serving generations, verified candidate, fleet revision/mode/readiness and staged-open residency |
| Rollout rejected | Every active/within-horizon version needs a verified serving binding; an empty scope cannot be Datastore-served |
| New logical index fails activation | Promote its artifact first; check `expected_active` and the returned `activated` flag |
| `/readyz` fails after rollout/restart | Required artifact hydration, verification, compatible engine and disk/L2 availability; inspect each replica |
| Startup rejects retention | Retention must cover the configured horizon; increasing the horizon leaves the derived retention default unchanged |
| Shadow produces no evidence | Nonzero sample rate, shadow mode, available candidate bindings and counters for skipped/dropped/timed-out comparisons |
| Query succeeds but has wrong ranking | Check actual engine/envelope, candidate bindings and fusion/recall against baseline; rollback until explained |

Keep an acceptance record with image digest, logical versions, artifact IDs,
generations, rollout rows, fleet coverage, quality measurements and rollback
results. Store no passwords or provider keys in that record.

The local walkthrough was exercised against the published `1.0.0` image with the
two-document starter corpus: all seven PowerShell blocks, file-volume permissions,
mirror backfill/verification, prewarming, promotion, Datastore retrieval, Server
recreation, old and new sessions, retained ledger data, PostgreSQL rollback and
a queued backfill with `complete: true` passed. No model calls were made. This
does not validate cloud L2 permissions, approximate-vector recall, a fleet with
declared promotion expectations, or a direct-build rollout; test those separately
for the deployment that uses them.

## 10. Related Datastore documentation

These are the existing Datastore references and the adjacent deployment guides:

| Document | Datastore coverage |
|---|---|
| [Root README: derived indexes](../../../README.md#other-document-stores-and-derived-indexes) | Relationship to ledger/document storage and quick deployment overview |
| [Server environment reference](../../README.md#configuration-env-vars) | Full Server configuration, including Datastore settings |
| [Architecture §5.2](../concepts/architecture.md#52-the-datastore-tier-immutable-search-artifacts) | Engine boundary, immutable artifacts and no-fallback serving |
| [Developer guide §8A](dev-guide.md#8a-the-datastore-plane-derived-indexes-beside-postgresql) | Datastore architecture, lifecycle, API behavior, readiness and development evidence |
| [Developer guide §4](dev-guide.md#4-workspace-tour-the-crates-and-their-boundaries) | Crate map and retrieval coordinator; see the Datastore discussion in that chapter |
| [Developer guide §10](dev-guide.md#10-ci-and-the-path-to-production) | CI boundaries, Docker mounts and deployment considerations |
| [Operator CLI](../ops/mmctl.md) | Exact `mmctl datastore` commands, arguments and generation handling |
| [REST reference](../api/rest.md) | Datastore-plane route table, auth roles, DTO fields and ServerApiService transport |
| [OpenAPI reference](../api/openapi.json) | Generated request/response schemas for artifacts, jobs, selectors and activation |
| [Error reference](../api/errors.md) | `datastore-unavailable` and other request/refusal contracts |
| [Deployment runbook](../ops/deployment-runbook.md) | Image rollout and Datastore-to-PostgreSQL rollback |
| [Backup/restore runbook](../ops/backup-restore.md) | Recovering database state and independently stored artifacts |
| [Artifact contract](../../contract/datastore/README.md) | Canonicalization, manifests, identity vectors and compatibility rules |
| [Getting started](getting-started.md) | The PostgreSQL corpus baseline used by this walkthrough |
| [Source stores](source-stores.md) | Source/cloud configuration and artifact-client credential prerequisites |
| [Managing keys and secrets](managing-key-and-secrets.md) | Database and cloud credential injection/rotation |
| [Creating a lab](creating-a-lab.md) | Corpus-specific evaluation and acceptance for candidate retrieval behavior |

Implementation details can be checked against
[capability resolution](../../src/munarium-retrieval/src/capabilities.rs),
[configuration validation](../../src/munarium-retrieval/src/config.rs),
[artifact builds and promotion](../../src/munarium-server/src/datastore_builds.rs),
[serving and rollout](../../src/munarium-server/src/datastore_serving.rs) and
[durable jobs](../../src/munarium-server/src/datastore_jobs.rs).

## Semantic vector storage

PostgreSQL stores 1,024-dimension semantic vectors in
`semantic_chunk_vectors` and other supported dimensions in
`semantic_chunk_vectors_any`. Both tables belong in database backups and
restores. The index manifest records the dimension used for routing; retired
inactive index vectors are reclaimed with their chunks. Of an index with its
[passages only in parts](#passages-only-in-the-parts-of-an-index), the tables hold
only the vectors of the part that is being built.

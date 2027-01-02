<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Scaling

Grow Server, Matrix and Lens independently as tenants, users, documents,
collections, sources, queries and agents increase. First measure the limiting
resource, then add capacity where it helps. More replicas do not remove a
shared database limit or make one serialized model session run in parallel.

Nothing on this page is decided. Recommendations, priorities and S/M/L sizes
are engineering judgments, not measured capacity or delivery commitments.
Accepted decisions in the linked roadmaps remain in force.

**Server 1.7.** The Server sections below review 1.6. What Server 1.7 does
for scale is in [the scaling levels](../../server/docs/scaling/README.md):
four levels from small to extra large, what each runs on, the state of the
work and how a level is proved. Where this page and those pages differ on
Server 1.7, those pages govern. Matrix and the suite-wide units stay as
proposed here. The Lens section describes the snapshot named below; since
then Lens groups the compatible inputs of one request on a graphics
processor where its FP16 graph passes the check at startup, reserves
capacity for small requests and bounds its tokenizer queue. That is the
first step of SC11; session pools (SC10) and batching across requests
remain proposed.

**Revisions read.** The current-state review used Server
`a488f94e689e66dfacb32093c41898da9d485490`, Matrix
[`6c8468c50235b74212408c44ecb193dc8b8a7e1d`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/README.md)
and Lens
[`f0046322d45d6754eedec46d6a51ef80425da29e`](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/README.md).
These are source snapshots describing the 1.6 implementation, not a new
qualification of the published images. No load or cloud runs were performed
for this page.

## Relationship to the other plans

This page connects scaling work; the following pages own the existing items.
Selecting an SC unit includes its linked prerequisites, not a second copy of
their implementation.

| Owner | Scaling dependency |
|---|---|
| [Architecture: Server 1–9, Matrix 1–9, Lens 1–6](architecture.md) | Feature boundaries, store traits, typed settings, adapter identity and transport, Lens pipeline and session pools. Use the target crates in [Where roadmap features live](architecture.md#where-roadmap-features-live); names marked new there remain proposed |
| [Operations](operations.md) | HA/DR qualification, zero-downtime upgrades, active-passive regions, sizing baselines and tenant/application quotas |
| [Deployment](deployment.md) | Product and suite charts, external databases, several Matrix deployments, resource settings and autoscaler packaging |
| [Telemetry](telemetry.md) | The accepted profile, bounded metric labels, request propagation and optional traces. No new cross-workspace telemetry crate |
| [Usage U7](usage.md#u7-capacity-and-scaling-advisor) and [U8](usage.md#u8-measured-cost) | Capacity advice and cost reporting. Scaling measurements feed these features; the advisor does not apply changes |
| [Core retrieval scale](core.md#retrieval-filters-and-scale) | Metadata filters, approximate semantic search and semantic Datastore serving |
| [Agent design](agentic.md#2-decisions) | Accepted D1–D9, especially separate workers, fenced claims and shared budget reservations. The accepted [MCP tool-set decisions](core.md#decisions) are unchanged |

## Server

### 1.6 today

| Area | Current behavior and scaling boundary | Evidence |
|---|---|---|
| Processes and durable state | Several Server instances can share one PostgreSQL database. Ledger state, idempotency, sessions and runbook progress are shared. Memory mode is not a cluster store. Source bytes must also be shared; a local file path needs a shared mount | [Clustering](../../server/docs/ops/clustering.md), [configuration validation](../../server/src/munarium-server/src/config.rs) |
| Write ordering | A lineage head row lock serializes sequence allocation within that lineage. Independent lineages can progress separately; adding replicas does not parallelize writes to one hot lineage. Runbook execution holds a separate advisory-lock connection | [Ledger store](../../server/src/munarium-store-pg/src/lib.rs), [clustering pool math](../../server/docs/ops/clustering.md#pool-math) |
| Database connections | Default pool maximum is 10 per process, minimum 2. Runbook lock connections sit outside that pool. There is no separate read-replica route in the documented cluster deployment | [Configuration](../../server/src/munarium-server/src/config.rs), [clustering](../../server/docs/ops/clustering.md) |
| Request admission | The default ceiling is 512 per plane per process. Admission sheds immediately rather than queuing. Optional heavy-work limits and a control reserve divide that capacity. The native gRPC bridge consumes REST admission; MCP has an additional bound within REST admission | [Admission and its limits](../../server/docs/ops/admission.md), [admission code](../../server/src/munarium-server/src/admission.rs), [MCP operations](../../server/docs/ops/mcp.md) |
| Builds and workers | An opt-in durable build queue has leases, claim generations, bounded retries and drain handling. Each enabled builder loop executes one claimed job at a time. The chart can run builders separately from serving replicas. FIFO is the default; tenant-fair claiming is opt-in. This does not move every inline runbook operation into the queue | [Builder loop](../../server/src/munarium-server/src/datastore_jobs.rs), [job store](../../server/src/munarium-store-pg/src/jobs.rs), [builder deployment](../../server/deploy/helm/munarium/README.md#builder-group), [inline work classes](../../server/docs/ops/admission.md#classification) |
| Caches and replicas | Registry caches refresh after a default 15-second TTL. Provider embedding caches and admission are per process. Console sessions use PostgreSQL when available. All replicas count the provider rate windows together in PostgreSQL | [State](../../server/src/munarium-server/src/state.rs), [console sessions](../../server/src/munarium-server/src/console_sessions.rs), [cluster staleness contract](../../server/docs/ops/clustering.md) |
| Retrieval and partitions | Collection chunks are partitioned by collection, with hash-vector and lexical indexes. Learned semantic vectors are different: supported dimensions are 64–4,096, and their search scans one index version exactly. The ledger also has time partitions. Neither arrangement routes tenants to independent databases | [Server capability record](../../server/README.md#what-is-built-and-what-is-not), [semantic implementation](../../server/src/munarium-retrieval-pg/src/semantic.rs), [ledger partitions](../../server/src/munarium-store-pg/src/partitions.rs) |
| Datastore | Immutable derived artifacts can move eligible search work out of PostgreSQL. Durable artifacts are L2; local hydrated files are L1; open shards are L0. The catalog remains in PostgreSQL. Serving requires verified bindings and retained versions. Learned semantic indexes are not served in Datastore mode | [Datastore guide](../../server/docs/guides/datastore.md), [capabilities](../../server/src/munarium-retrieval/src/capabilities.rs), [inference limitations](../../server/docs/guides/inference-endpoints.md#limitations) |
| Storage growth | Sources, retained index versions, audit and evidence have different lifetimes. The extraction reuse cache has per-entry bounds but no automatic total-size eviction. More history therefore needs storage as well as CPU | [Retention inventory](../../server/docs/ops/retention-inventory.md), [extraction cache and pruning](../../server/docs/guides/datastore.md#prune-the-extraction-cache) |

The largest document, answer, evidence table and request that Server accepts
are covered in [Server limits](limits.md).

**Likely bottlenecks, to measure:** database I/O and connection waits, exact
semantic scans, a hot lineage, build CPU and staging disk, cold artifact
hydration, and inference latency. These are deductions from the paths above,
not a ranking established by benchmarks. No verified maximum tenant, user,
collection or document count is established here.

### What can be done now

- **Scale a shared-database deployment.** Use `MUNARIUM_STORE=postgres`,
  shared `MUNARIUM_SOURCE_STORE` storage, a unique `MUNARIUM_INSTANCE_ID`
  and a consistent `MUNARIUM_REPLICA_COUNT`. Keep
  `MUNARIUM_REGISTRY_TTL_SECS` positive. Budget all serving and builder
  pools, runbook lock connections and rollout surge against database capacity.
  The chart's replica count includes its builder group; its
  bare default omits that setting. Follow the
  [replica-count rules](../../server/deploy/helm/munarium/README.md#replica-count-and-provider-limits).
- **Size admission with the database.** Server derives defaults from its processors,
  its memory and what the database permits, and reports whether all planned
  Servers fit. Tune `MUNARIUM_DB_MAX_CONNS`,
  `MUNARIUM_MAX_CONCURRENCY`, `MUNARIUM_HEAVY_CONCURRENCY` and
  `MUNARIUM_CONTROL_RESERVE` from measured waits and memory. Raising them
  together without a connection budget can move overload into PostgreSQL.
  These are restart settings, not live controls. See [admission](../../server/docs/ops/admission.md).
- **Separate builds.** Use `builder.enabled` and `builder.replicas`, or
  `MUNARIUM_DATASTORE_BUILDER=enabled` on dedicated processes. Consider
  `MUNARIUM_DATASTORE_JOB_SCHEDULING=tenant_fair` after checking the
  [job scheduling contract](../../server/src/munarium-store-pg/src/jobs.rs).
  Set `MUNARIUM_SHUTDOWN_GRACE_SECS` and the deployment termination grace
  for actual build durations. More builders still consume database,
  source-store and inference capacity.
- **Size the retrieval working set.** For eligible collections, follow the
  measured mirror/shadow/verify/promote path in the [Datastore guide](../../server/docs/guides/datastore.md).
  Settings include `MUNARIUM_RETRIEVAL_MODE`,
  `MUNARIUM_DATASTORE_ARTIFACT_STORE`, `MUNARIUM_DATASTORE_LOCAL_ROOT`,
  `MUNARIUM_DATASTORE_L1_HIGH_WATERMARK`,
  `MUNARIUM_DATASTORE_L1_LOW_WATERMARK` and
  `MUNARIUM_DATASTORE_L0_OPEN_SHARDS`. They size caches, not authoritative
  storage. Retain versions for the supported pin horizon and keep rollback
  data. The [configuration table](../../server/README.md#configuration-env-vars)
  gives defaults and backend prerequisites.
- **Reduce work per answer deliberately.** Measure collection fan-out,
  retrieval candidate counts, rerank depth and context size using the
  [retrieval sizing guide](../../server/docs/guides/retrieval-sizing.md).
  A smaller candidate set is a quality trade-off requiring evaluation,
  not a free throughput gain. Prune only under the documented retention
  rules; a storage limit must not silently erase historical evidence.

### Proposed scaling work

**SC1 — Replica coordination and independent worker capacity (M).** Extend
`munarium-server` startup, fleet reporting and `munarium-providers` rate
accounting, following architecture Server items 1, 3 and 5. Describe which
state is durable, cached or local for each feature. Keep daily accounting distinct from minute-rate admission.
Check rollout overlap and process loss before permitting automatic replica
changes. Durable sessions, idempotency, revocations and audit must behave
the same on the next replica. Depends on SC12 measurements and the typed
settings/lifecycle refactors. This improves an existing replica model;
it does not require moving every cache to another service.

**SC2 — Read routing and database connection budgets (L).** Add primary and
optional read pools behind the feature store traits from architecture Server
item 2, implemented in `munarium-store-pg` and `munarium-retrieval-pg`.
Classify reads before routing them. Writes, locks, audit admission, budget
reservations and current authorization stay on the primary. A historical
read may use a replica only after it has reached the required commit and
contains the pinned version. Current access and source-denial checks still
run. Wait within a bound or use the primary when freshness cannot be proven;
never return an older result as current. Account for all pools, also behind
a [connection pooler](../../server/docs/ops/connection-pooler.md). Depends on SC1,
SC12 and the store-trait refactor. Accept when lag and failover tests preserve
read-after-write, pin resolution and access checks.

**SC3 — Tenant placement and large collections (L).** Start with separately
deployed groups of tenants, each with its own primary database and stores.
Add a tenant placement record and reviewed migration procedure in the planned
`admin` feature crate and store layer, using the
[tenant lifecycle work](administration.md#tenant-lifecycle). Keep a lineage,
its idempotency receipts and its history together. Do not split one hot
lineage to bypass ordering. For a large collection, measure partition counts,
planner time and index maintenance before changing the existing partition
scheme. Collection routing across databases is a later extension: it needs
bounded fan-out and complete per-collection provenance. Depends on SC2,
SC12 and tenant lifecycle. Accept migration only when old pins resolve,
tenant boundaries hold and routing changes cannot produce two writers.

For SC3, rehearse the [tenant handover](administration.md#recovering-a-tenant-operation)
in a maintenance window. Record a durable transfer ID and both installation
identities. Verify that the former writer stays blocked after a restart or
restore. Check current access, holds, historical citations and pending
work at the destination. Interrupt the move before and after its first live
write. Before that write, test a reviewed return to the isolated source
after blocking the target. After a live write, reconcile later changes
before a reverse migration. If ownership is uncertain, keep both sides
closed to writes and report the unresolved handover.

**SC4 — Retrieval tiers and bounded caches (L).** Deliver the existing
[core retrieval scale items](core.md#retrieval-filters-and-scale) in
`munarium-retrieval`, `munarium-retrieval-pg` and `munarium-datastore`.
Use SC12 to choose approximate-index thresholds and measure recall against
the exact path. Add cache accounting and bounded extraction-cache eviction
in the retrieval/store layers. A cache key must bind tenant, immutable
version, query/filter inputs and embedding identity where relevant. Recheck
current access, denial and retention on every hit; a point-in-time data pin
does not freeze permission. Cache derived work before considering complete
answers; reviewed answer reuse belongs to [learning L5](learning.md#l5-certified-answers).
Depends on architecture Server items 2 and 6 and SC12. Promotion, rollback,
artifact integrity and historical availability remain mandatory.

**SC5 — Fair background work and quotas (M).** Extend existing job scheduling
in `munarium-runbooks`, the extracted runbook feature and
`munarium-store-pg`, rather than adding another queue for builds. Bound
enqueued work by tenant, collection and job kind; expose oldest waiting work
and reasons for refusal. Move selected long inline operations to durable jobs
only with compatible API receipts. Request and storage limits remain the
[operations quota item](operations.md#rate-limits-and-quotas-per-tenant-and-application),
in `munarium-access` and its counter store. Depend on SC12 and architecture
Server items 1–5 as applicable. Acceptance includes a busy tenant alongside
a small one, cancellation during publication, stale claims and retry after
a lost reply. No retry may double-publish or bypass approval.

## Matrix

### 1.6 today

| Area | Current behavior and scaling boundary | Evidence |
|---|---|---|
| Processes | One binary selects `all`, `control`, `query`, `sync` or `reconcile`. Role-specific routes and loops allow separate deployments. Every role requires the Matrix PostgreSQL store, including query for journaling | [Architecture](../../matrix/docs/concepts/architecture.md), [configuration](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/config.rs) |
| Queues and workers | Sync and reconcile use separate PostgreSQL job tables and `FOR UPDATE SKIP LOCKED` claims. Each process starts one serial loop per enabled background role. Idle loops poll every two seconds. Folder polling is also scheduled. Interactive queries execute directly rather than joining those queues | [Role loops](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/roles.rs), [queue store](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-store/src/queue.rs) |
| Limits | Source limits default to 10,000 rows, 8 MiB and an 8,000 ms statement timeout. Hourly source budgets are optional, with durable reservations serialized per tenant/source. `MUNARIUM_MATRIX_MAX_CONCURRENCY` is parsed and reported, but the inspected runtime does not use it to size a worker pool or query admission semaphore | [Asset limits](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-types/src/assets.rs), [budget store](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-store/src/budget.rs), [configuration](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/config.rs), [query execution](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/execute.rs) |
| Pools and cache | The Matrix store pool defaults to 10. The adapter factory opens an adapter per unit of work; it has no shared per-source pool cache. Its PostgreSQL adapter pool is capped at the smaller of the configured pool maximum and four. Concurrent work can therefore create several source pools | [Configuration](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/config.rs), [adapter factory](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/runtime.rs) |
| Materialization and documents | Record sync tracks checkpoints. Document sync processes pages and commits listing/cursor state after its upload work; incomplete traversals do not justify deletion sweeps. More jobs must not turn an incomplete traversal into a complete inventory | [Record sync](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-workers/src/sync.rs), [document sync](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-workers/src/document_sync.rs) |
| Reconciliation | Observation reads a bounded snapshot and expands rows into property observations in memory. Completeness is explicit. A source count increase means more queued passes; a large source also increases each pass's memory and source-read cost | [Observation](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-workers/src/observe.rs), [reconciliation](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-workers/src/reconcile.rs) |
| Suite connection | Server selects one Matrix deployment, with an optional separate control address for that same deployment. Separate Matrix estates need the already planned connection registry | [Server Matrix client](../../server/src/munarium-server/src/evidence_providers.rs), [deployment plan](deployment.md#several-matrix-deployments-per-server) |

**Likely bottlenecks, to measure:** one long job delaying its role's next
job, repeated adapter connection setup, source throttling, the shared store,
Server upload/seal latency and large reconciliation batches. Queue claims
are evidence of a scale-out mechanism, not proof of unlimited throughput or
uniform recovery guarantees for every job kind.

### What can be done now

- Split roles with `MUNARIUM_MATRIX_ROLE` so bulk sync and reconciliation
  do not share a process with interactive queries. Add workers for
  independent jobs against the same Matrix database, with unique
  `MUNARIUM_MATRIX_INSTANCE_ID` values. Use the
  [role implementation](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/roles.rs)
  and qualify recovery for the selected job kinds before raising concurrency.
- Size `MUNARIUM_MATRIX_DB_MAX_CONNS` across all role instances, separately
  from connections to customer sources. The configuration minimum is two
  for `sync` and three for `all`. Adjust `MUNARIUM_MATRIX_JOB_LEASE_SECS`
  from measured job duration; its default is 300 seconds. A longer lease
  increases recovery delay and is not a replacement for safe renewal and
  ownership checks. Raising `MUNARIUM_MATRIX_MAX_CONCURRENCY` alone adds
  no worker parallelism. See [configuration](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/config.rs)
  and [role settings](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/roles.rs).
- Tune source `spec.limits.maxRows`, `maxBytes`, `statementTimeoutMs` and
  `budgetPerHour`, with reviewed queries that read only the needed data.
  Where the adapter supports it, use incremental sync. An operator may
  point a source at an approved reporting replica or landing export;
  verify its schema, identity and freshness as a new source configuration.
  A replica does not create historical replay support. See [asset grammar](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-types/src/assets.rs)
  and [adapter coverage](../../matrix/docs/adapters/build-matrix.md).
- For role-split integration, configure Server's
  `MUNARIUM_MATRIX_BASE_URL` and `MUNARIUM_MATRIX_CONTROL_URL` for the
  query and control endpoints of that one deployment. Keep folder mounts
  and credential availability consistent across workers that may claim
  those sources. Splitting unrelated Matrix deployments is not equivalent
  to adding role replicas; see [deployment](deployment.md#several-matrix-deployments-per-server).

### Proposed scaling work

**SC6 — Bounded workers and source admission (M).** Add typed per-role worker
limits to `munarium-matrix-server` configuration and `roles.rs`, and bounded
query admission shared by REST, gRPC and MCP execution. Extend
`munarium-matrix-store` queue selection with tenant/source fairness and
in-flight source limits. Reserve capacity for operator reads and stop/drain
operations. Establish renewal, current-claim checks and idempotent publication
for each job kind before running more of it concurrently. Depend on SC12
and architecture Matrix items 4 and 9. Acceptance measures both small-source
latency under a large-source backlog and recovery after worker loss, without
duplicate output, skipped checkpoints or a false complete result.

**SC7 — Adapter connection reuse and bounded connector concurrency (M).**
Add bounded pools to the adapter factory and bounded page/download work in
`munarium-matrix-workers` and the relevant `munarium-matrix-docsource-*`
crates. Use the proposed `munarium-matrix-identity` and
`munarium-matrix-transport` crates from architecture Matrix items 1–4.
Key reuse by tenant, source revision, class, credential identity and connection
policy; invalidate on re-apply or credential change. Give every source a
connection and request budget, with bounded retry backoff. Advance a cursor
only after all work represented by that cursor is committed. Depends on SC6
and those refactors. Test reordered downloads, partial failures, credential
rotation and source throttling. Never pool across authority boundaries.

**SC8 — Reconciliation and scheduling at large source counts (L).** Extend
`munarium-matrix-workers` observation/reconciliation and
`munarium-matrix-store` checkpoints with bounded, resumable partitions of a
pass. Each partition needs a stable source snapshot or declared consistency
rule, and a final coverage record. Preserve whole-pass duplicate/alias checks
across partitions. Missing-source findings require complete coverage, not
absence from one page. Add fair due-work selection and stagger full scans so
many sources do not refresh together. Depends on SC6, SC7 and SC12; any wire
change uses architecture Matrix item 7's publisher/re-vendor process. Verify
identical sealed results and findings against the unpartitioned reference,
including restart between pages and permission withdrawal during a scan.

**SC9 — Placement across Matrix deployments (M).** Use the existing
[several-deployments item](deployment.md#several-matrix-deployments-per-server),
with its Server connection registry, deployment-keyed client and console
admin API. Add capacity placement by source group and region, and show the
deployment in provenance and operational reports. Keep budgets and source
checkpoints with their owning Matrix store. A move must quiesce or fence the
old worker before enabling its replacement. Depends on SC6, SC12 and the
connection-registry item. This does not make replicas of one Matrix database
independent source owners. Test same-named assets in separate deployments,
contract compatibility and migration without duplicate materialization.

## Lens

### 1.6 today

| Area | Current behavior and scaling boundary | Evidence |
|---|---|---|
| Process and state | A service process loads verified model artifacts and keeps stage state and admission in memory. The request path has no database, durable work queue or result cache. Restart reloads models; readiness depends on startup probes | [Service](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/lib.rs), [serving guide](../../lens/docs/operations/serving.md) |
| Real execution | Each gte stage owns one ONNX Runtime session behind a mutex. Embedding inputs and rerank pairs run one at a time, with tensor batch size one. Several admitted requests do not mean several simultaneous model executions within that stage | [gte backend](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/gte.rs) |
| Bounds | Defaults are 256 KiB request body, 64 items, 512 tokens per input/pair, 16,384 tokens per request, four in flight and 16 waiting per stage, with a one-second admission wait. Both stages receive the same limit configuration. A permit remains held while blocking work finishes, even after caller disconnection | [Configuration](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/config.rs), [admission](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/admission.rs), [handlers](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/lib.rs) |
| Device and identity | CPU uses INT8; CUDA uses FP16 when available in the CUDA build. Auto mode can select CPU. Model/precision identity changes require a new semantic index. CUDA has a single-host pilot, while production qualification remains pending | [README](../../lens/README.md), [device selection](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/config.rs) |
| Replicas | Independent processes can sit behind an endpoint, but each must advertise the enrolled stage identity and pass readiness. Each replica needs model memory and load time. There is no capacity metric endpoint in the inspected router | [Serving rules](../../lens/docs/operations/serving.md), [router](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/lib.rs) |

**Likely bottlenecks, to measure:** serialized model execution, tokenization,
CPU thread contention, model memory and GPU memory. A larger queue absorbs a
burst but can increase tail latency without increasing throughput.

### What can be done now

- Add identical Lens replicas behind the configured inference endpoint.
  Verify exact stage/model identity and authenticated readiness on every
  replica. Keep CPU and CUDA identities in separate pools; `LENS_DEVICE=auto`
  must not silently mix them behind one enrollment. Use the
  [serving guide](../../lens/docs/operations/serving.md)
  and [Server enrollment](../../server/docs/guides/inference-endpoints.md).
- Tune `LENS_MAX_IN_FLIGHT`, `LENS_MAX_QUEUE`, `LENS_QUEUE_TIMEOUT_MS`,
  `LENS_MAX_ITEMS`, `LENS_MAX_INPUT_TOKENS` and `LENS_MAX_BATCH_TOKENS`
  within measured memory and end-to-end deadlines. `LENS_MAX_BODY_BYTES`
  bounds request size. These settings are in [config.rs](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/config.rs).
  Raising admission does not remove the model mutex; a request containing
  many items is not yet a tensor batch.
- Allocate CPU and memory for model replicas before adding them. A GPU
  deployment can use the existing CUDA image and `LENS_DEVICE=cuda`, subject
  to the [GPU qualification work](lifecycle.md#lens-on-gpus-in-production).
  Keep verified model files local/read-only and allow startup time before
  routing traffic. No throughput or cost advantage is asserted here.

### Proposed scaling work

**SC10 — Session pools and stage-specific limits (M).** Deliver architecture
Lens items 4 and 6 after its API/pipeline split (items 1 and 2). Resolve the
execution target once, build a bounded session pool in the gte backend and
derive admission from available execution slots. Cap CPU threads and model
memory per process; a session pool may duplicate model memory. Retain permits
until real work finishes and drain before removing a replica. Depends on
SC12 and those Lens items. Test simultaneous requests, cancellation, output
validation and unchanged model identity. Measure throughput and p95 latency
against one session before changing defaults.

**SC11 — Tensor batching and GPU utilization (M).** Add bounded batching to
the Lens stage pipeline and `gte.rs`: combine compatible inputs into one
model execution, pad within token bounds and return outputs to the original
request/item order. Start with batching within one request; evaluate batching
across requests only with a maximum wait and placement-compatible pools.
Do not mix model identities or let one request receive another's output.
Depends on SC10 and the existing GPU qualification item. Test embedding
normalization, rerank ordering, numerical tolerance, overlong inputs and
memory pressure. Admission, waiting and execution time must remain separately
visible. A faster GPU result with different retrieval quality is a candidate
requiring evaluation, not an automatic replacement.

## Suite-wide work

**SC12 — Capacity signals and reproducible sizing (M).** Extend the existing
[sizing baseline work](operations.md#sizing-guide-and-performance-baselines)
and [telemetry profile](telemetry.md#work-units). Add missing measurements in
each product's telemetry module and local benchmark tools; put cross-release
benchmark scenarios in the proposed `munarium-bench` repository. Feed
`munarium-usage` U7/U8 through the declared report/metrics interfaces.

Measure accepted throughput and p50/p95/p99 latency together with refusals,
errors and quality. Separate offered load from completed work. Vary tenants,
active users and agents, documents and chunks, collection fan-out, source
count, change rate, model input length and retained history. Include one busy
tenant beside several small tenants, simultaneous builds and queries, cold
and warm caches, source throttling and rolling replacement. Record versions,
model identities, hardware, settings and dataset hashes. No-content metrics
must follow the accepted bounded-label rules; tenant detail belongs in
authorized usage reports.

| Product | Signals needed to explain capacity |
|---|---|
| Server | Admission use/shedding, pool acquisition wait, database I/O and lock wait, queue age, build rate, retrieval time and recall, cache residency/hydration, staging and retained bytes, provider reservation pressure |
| Matrix | Queue age and completed jobs by kind, source lag, active work, store/source connection pressure, throttling and retries, rows/bytes per pass, incomplete coverage and checkpoint age |
| Lens | Queued and running work per stage, queue expiry, tokenization and execution time, items/tokens per execution, model load time, process and device memory, device utilization |

Tests must also assert tenant isolation, append-only history, old pins,
provenance, sealed-result identity and access denial under load. A benchmark
that drops checks or accepts incomplete evidence is not a capacity result.
SC12's initial baselines precede tuning; later runs validate selected SC
changes. Telemetry T1/T2/T5 and usage U1/U4 are linked work, not replacements
for durable audit.

**SC13 — Safe autoscaling policies (M).** Add policies to the product charts
under the existing [production chart work](deployment.md#production-settings-in-the-charts).
Scale Server on sustained admission pressure only when database and
downstream headroom exist. Scale builders and Matrix workers on oldest
eligible work and completion rate, not queue count alone. Scale Lens on
stage queue age and execution use, allowing model-load and GPU scheduling
time. Add minimum/maximum replicas, a stabilization period, warm-up readiness
and bounded drain. Do not retry submitted inference at the load balancer.
Depends on SC1, SC5, SC6, SC10, SC12 and the charts. The operator enables
these infrastructure policies; U7 remains advice-only. Test a burst, scale-in
during work and a slow dependency without an endless scale-out response.

**SC14 — Regional capacity and recovery (L).** Extend the existing
[active-passive region plan](operations.md#multi-region-active-passive-deployment)
after [HA/DR](operations.md#qualified-high-availability-and-disaster-recovery)
and [upgrade qualification](operations.md#zero-downtime-upgrades). Use each
product's `deploy/` and `tools/` plus readiness/drain hooks. Size the
standby for the accepted failover load, database replication lag, object
replication and cold caches/models. Fence the former writer before promotion;
keep one primary for each ordered ledger. Recovery must include Matrix
checkpoints and sealed evidence as well as Server state. Independently owned
tenant groups may have different home regions after SC3/SC9, without claiming
cross-region active-active writes. Depends on SC3, SC9, SC12 and the linked
operations work. Record measured recovery time and data loss bounds, and
honor [residency rules](data-protection.md#data-residency-legal-hold-and-erasure).

**SC15 — Agent and scheduled-work capacity (M).** Extend the accepted
[AG-04 queue](agentic.md#ag-04-run-queue-worker-claims-and-recovery),
[AG-06 budgets](agentic.md#ag-06-budgets-and-cost-accounting) and schedule
limits in `munarium-agents`, its store implementation and the optional
`agent-worker`. Give interactive work, background research and evaluations
separate bounded capacity shares. Cap fan-out and stagger schedules; a burst
of agents must not multiply every downstream queue. Worker scaling uses the
run controller API only, never direct database access. Depends on SC5, SC12
and the agent foundations. Test stale claims, revoked authority, lost receipts
and unknown usage: scaling must retain reservations and stop dependent work,
not make retries appear free.

**Cost is part of sizing.** Combine [U8](usage.md#u8-measured-cost) with load measurements to compare
cost per completed answer, indexed document and successful sync at the same
quality and latency target. Include database capacity, retained versions,
source calls, object requests/egress, idle standby capacity, model memory and
GPU idle time. Show entered prices as estimates and unpriced use separately.
Cache retention and batch size are cost/latency trade-offs, not universal
defaults. Paid qualification needs an environment owner, availability check,
cost authority and expiry; this plan authorizes no such run.

## Growth stages

These are planning stages, not licensed tiers or supported numerical limits.
SC12 supplies numerical thresholds only after measurement. Each selected unit
also needs the prerequisites in the work table. For Server 1.7 the
[scaling levels](../../server/docs/scaling/README.md) give each level its
sizes and rates as targets; they are not measured capacity either.

| Stage | Typical pressure | Deployment/configuration now | Proposed work to select |
|---|---|---|---|
| Small team | Modest query load; occasional builds and sync | PostgreSQL-backed Server, Matrix `all` if needed, one Lens endpoint; bounded requests and retained history | SC12 first; linked sizing and telemetry foundations |
| Department | More concurrent users, sources and collections; builds compete with questions | Shared-database Server replicas, separate builders, Matrix role split, identical Lens replicas; measure connection totals | SC1, SC5, SC6, SC10; SC4 when retrieval measurements justify it |
| Enterprise | Uneven tenants, sustained source changes, large collections, reporting and agents | Dedicated resource budgets per product and role; reviewed source replicas/exports; larger verified artifact working sets | SC2, SC4, SC7, SC8, SC11, SC13; SC3/SC9 for placement; SC15 when managed agents are enabled |
| Multi-region | Residency, regional loss and long network paths | Keep a declared home for each writer and place compute near its stores | SC14 after HA/DR; SC3/SC9 for independently placed groups; regional SC12 baselines |

## Work units

S means a bounded local change, M a coordinated feature, and L a storage,
consistency or cross-product change. Sizes exclude the separately linked
refactors and qualification infrastructure.

| Unit | What | Components | Size | Depends on |
|---|---|---|---|---|
| SC1 | Replica state inventory, shared rate reservations and rollout coordination | Server | M | SC12 initial baseline; architecture Server 1, 3, 5 |
| SC2 | Read routing with freshness checks and connection budgets | Server | L | SC1, SC12; architecture Server 2 store traits |
| SC3 | Tenant placement and reviewed migration; collection-scale assessment | Server | L | SC2, SC12; tenant lifecycle |
| SC4 | Retrieval scale integration and bounded caches | Server | L | SC12; core retrieval items; architecture Server 2, 6 |
| SC5 | Fair bounded background work and quota integration | Server | M | SC12; operations quotas; relevant architecture Server 1–5 |
| SC6 | Matrix role workers, query admission and source fairness | Matrix | M | SC12; architecture Matrix 4, 9 |
| SC7 | Adapter pool reuse and bounded connector concurrency | Matrix | M | SC6; architecture Matrix 1–4 |
| SC8 | Resumable reconciliation and large-source scheduling | Matrix, Server for changed wire consumers | L | SC6, SC7, SC12; Matrix 7 for contract changes |
| SC9 | Capacity placement across Matrix deployments | Server, Matrix | M | SC6, SC12; deployment connection registry |
| SC10 | Lens session pools and stage-specific limits | Lens | M | SC12; architecture Lens 1, 2, 4, 6 |
| SC11 | Tensor batching and GPU utilization | Lens | M | SC10; lifecycle GPU qualification |
| SC12 | Capacity signals, load scenarios and sizing receipts | Server, Matrix, Lens; proposed `munarium-bench` | M | Existing measurement tools; telemetry T1/T2/T5, usage U1/U4 for integrated views |
| SC13 | Bounded autoscaling and drain policies | Server, Matrix, Lens | M | SC1, SC5, SC6, SC10, SC12; deployment charts |
| SC14 | Regional capacity and recovery qualification | Server, Matrix, Lens | L | SC3, SC9, SC12; operations HA/DR, upgrades and regions |
| SC15 | Agent capacity shares and schedule pressure controls | Server | M | SC5, SC12; AG-01–AG-06 and schedule elements when used |

**Recommended sequence:** establish SC12's method and baseline; then SC1,
SC5, SC6 and SC10. Use the measured bottleneck to select SC2/SC4 or SC7/SC8
or SC11. Placement and automatic scaling follow verified coordination;
regional qualification follows verified recovery. Do not require every
architecture refactor before a small measurement improvement, but put new
feature code at the boundaries the architecture plan names.

## Decisions needed

1. **First scale target.** For Server 1.7 the targets are the four
   [scaling levels](../../server/docs/scaling/README.md) and their
   [tests](../../server/docs/scaling/tests.md); the older, smaller workloads
   that follow remain for comparison between releases.
   Use the [named Server workloads](../../server/tools/capacity.json)
   and [receipt guide](../../server/docs/guides/measuring-performance.md#13-run-a-named-server-workload).
   The small, medium and large cases respectively use 1/3/10 tenants,
   10/100/1,000 users, 5/25/100 collections and 2,000/50,000/500,000
   documents with ten chunks each. Offer 1/10/50 retrievals per second.
   Use 2/10/50 Matrix sources in the [local suite](../../server/docs/guides/measuring-performance.md#run-the-local-suite).
   Require model-free retrieval p95 at most 500/500/1,000 ms, p99 at most
   two seconds, unexpected errors at most 0.1%, typed overload refusals,
   one new document searchable within five minutes excluding human approval,
   and each small neighbor's p95 at most 1.5 times its solo p95.
   Require intact access boundaries, history, pins, provenance and audit.
   Report answer time with a local stand-in without a threshold.
   Smoke checks the procedure only. The suite exercises local Matrix sync,
   a reference Lens model, process-cold and warm searches, tenant quotas
   and a single Server restart. SC12 still needs quiet-machine measurements
   including misses, cold and warm comparisons, sealed-result checks, Matrix
   and Lens load, source throttling, rolling replacement, the remaining
   workload dimensions and missing telemetry. SL8 and published sizing remain open.
2. **Shared database or partitioned deployments.** Recommendation: shared
   PostgreSQL and independent workers first; separate tenant groups when
   measured contention or residency requires them. Defer automatic
   cross-database collection queries until their consistency and coverage
   semantics are designed.
3. **Read-replica eligibility.** Recommendation: start with pinned immutable
   retrieval and explicitly stale-tolerant operational aggregates. Keep
   current authorization, locks, writes and reservations on the primary.
   Require a freshness proof before expanding the eligible reads.
4. **Queue infrastructure.** Recommendation: extend the existing PostgreSQL
   queues first. Consider an external broker only after measuring queue
   contention; it would not replace authoritative claims, checkpoints,
   receipts or budget state.
5. **Caching scope.** Recommendation: bounded derived-artifact and embedding
   reuse first, keyed by tenant and identity. No general cross-user answer
   cache. Certified answers remain learning L5 and still require access checks.
6. **Lens concurrency defaults.** Recommendation: retain conservative
   defaults until session-pool and batch measurements cover CPU and each
   qualified GPU target. Prefer explicit device/model pools over mixed auto
   selection behind one endpoint.
7. **Automatic capacity changes.** Recommendation: opt-in chart policies
   with measured limits and drain behavior after SC13. Keep U7 advisory,
   and leave enrollment, cutover, approvals and budgets with their existing
   authorities. This does not reopen telemetry, MCP or agent D1–D9.

## Verification limits

Source inspection establishes the mechanisms above, not their production
capacity. Maximum safe pool sizes, tenant/source counts, partition counts,
approximate-index thresholds, cache budgets, session-pool sizes and GPU
economics remain unmeasured here. Connector behavior varies by adapter;
see the [Matrix coverage record](../../matrix/docs/adapters/build-matrix.md)
for current qualifications and the [reviewed snapshot](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/build-matrix.md)
for the modes and environments covered by this review. No new connector, cloud,
multi-region or mixed-version qualification is claimed by this plan.
